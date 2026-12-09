import { createHash } from "node:crypto";
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { parse } from "smol-toml";
import {
	contractVersion,
	field,
	showContract,
	wireRequirement,
	type ContractVersion,
} from "../src/tools/contract-versions.js";

const domains = ["wire", "config"] as const;
const lockPath = "contracts/contracts.lock.json";
const openApiPath = "contracts/openapi/underlay.openapi.yaml";
const core = "rust/crates/underlay-core/src/";
const http = "rust/crates/underlay-http/src/";
const auth = "rust/crates/underlay-auth/src/";

function read(file: string): string {
	return readFileSync(file, "utf8").replaceAll("\r\n", "\n");
}

function normalizedSource(source: string): string {
	return source
		.split("\n")
		.map((line) => line.trim())
		.filter((line) => line.length > 0 && !line.startsWith("//"))
		.join("\n");
}

function fragment(source: string, pattern: RegExp, label: string): string {
	const match = source.match(pattern);
	if (!match) throw new Error(`Missing ${label} in the contract inputs.`);
	return normalizedSource(match[0]);
}

function cookiePrefix(source: string, constructor: RegExp, label: string): string {
	const config = fragment(source, constructor, label);
	return fragment(config, /^cookie_prefix:\s*[\s\S]+?,(?=\n(?:\w+:|\}))/m, `${label} prefix`);
}

function rustStructs(file: string): string[] {
	const declarations = Array.from(
		read(file).matchAll(/(?:^#\[[^\n]*\]\n)*^pub struct [^\n{]+(?:\{\n[\s\S]*?^\})?/gm),
		([declaration]) => normalizedSource(declaration),
	);
	if (declarations.length === 0) throw new Error(`No Rust envelope structs found in ${file}.`);
	return declarations;
}

function canonicalJson(value: unknown): string {
	return JSON.stringify(value, (_key, item: unknown) => {
		if (item === null || typeof item !== "object" || Array.isArray(item)) return item;
		return Object.fromEntries(
			Object.keys(item)
				.sort()
				.map((key) => [key, field(item, key)]),
		);
	});
}

function digest(artifacts: unknown): string {
	return createHash("sha256").update(canonicalJson(artifacts)).digest("hex");
}

function wireArtifacts(openApi: unknown) {
	const schemas = field(openApi, "components", "schemas");
	if (
		!schemas ||
		typeof schemas !== "object" ||
		Array.isArray(schemas) ||
		!Object.keys(schemas).length
	) {
		throw new Error(`${openApiPath} must declare components.schemas.`);
	}
	const cookieConfig = read(`${http}cookies/config.rs`);
	const adminCors = fragment(
		read(`${http}cors.rs`),
		/fn try_admin_cors_config\([\s\S]*?\n\}/,
		"canonical admin CORS",
	);
	const clientErrors = normalizedSource(read("ts/src/client/errors.ts"));

	return {
		schemas,
		envelopes: {
			rust: rustStructs(`${core}dto.rs`),
			pageList: rustStructs(`${http}page_list.rs`),
			openApiRust: rustStructs(`${http}openapi.rs`),
			typescript: normalizedSource(read("ts/src/client/envelopes.ts")),
		},
		errorCodes: {
			rustAuth: fragment(
				read(`${auth}errors.rs`),
				/pub fn code\([^\n]*\n[\s\S]*?\n    \}/,
				"AuthError::code",
			),
			rustRoleHierarchy: fragment(
				read(`${auth}role_hierarchy.rs`),
				/pub fn code\([^\n]*\n[\s\S]*?\n    \}/,
				"RoleHierarchyError::code",
			),
			clientAuth: [...new Set(clientErrors.match(/["']auth\.[a-z0-9_.]+["']/g))].sort(),
			header: fragment(
				read(`${http}errors.rs`),
				/^const ERROR_CODE_HEADER:[^\n]+/m,
				"error-code header",
			),
		},
		cookies: {
			defaultPrefix: cookiePrefix(
				cookieConfig,
				/^impl Default for AuthCookieConfig \{[\s\S]*?^\}/m,
				"default cookie config",
			),
			localDevPrefix: cookiePrefix(
				cookieConfig,
				/pub fn local_dev\(\)[\s\S]*?\n    \}/,
				"local development cookie config",
			),
			names: ["refresh_token_name", "logged_in_name", "csrf_token_name"].map((name) =>
				fragment(cookieConfig, new RegExp(`pub fn ${name}\\([^\\n]*\\n[\\s\\S]*?\\n    \\}`), name),
			),
			requestHeaders: [...read(`${http}cookies/extractors.rs`).matchAll(/header::([A-Z_]+)/g)].map(
				([, name]) => name,
			),
			responseHeaders: [...read(`${http}cookies/headers.rs`).matchAll(/header::([A-Z_]+)/g)].map(
				([, name]) => name,
			),
			adminCorsHeaders: [...adminCors.matchAll(/HeaderName::from_static\("([^"]+)"\)/g)]
				.map(([, name]) => name)
				.sort(),
		},
	};
}

function configArtifacts() {
	const dir = "ts/config/fixtures";
	const fixtures = readdirSync(dir)
		.filter((file) => file.endsWith(".json"))
		.sort();
	if (fixtures.length === 0) throw new Error(`${dir} has no JSON fixtures.`);
	return {
		fixtures: Object.fromEntries(
			fixtures.map((file) => [file, JSON.parse(read(`${dir}/${file}`))]),
		),
		standardEnvKeys: JSON.parse(read("ts/config/standard-env-keys.json")),
	};
}

function requireVersion(expected: ContractVersion, actual: unknown, label: string): void {
	if (showContract(expected) !== actual) {
		throw new Error(`${label} declares ${String(actual)}, expected ${showContract(expected)}.`);
	}
}

function currentContracts() {
	const openApi: unknown = Bun.YAML.parse(read(openApiPath));
	const rust = field(parse(read("Cargo.toml")), "workspace", "metadata", "underlay", "contracts");
	const ts = field(JSON.parse(read("package.json")), "underlay", "contracts");
	const splitConfig = field(
		JSON.parse(read("ts/config/package.json")),
		"underlay",
		"contracts",
		"config",
	);
	const wire = contractVersion(field(rust, "wire"), "Cargo wire");
	const config = contractVersion(field(rust, "config"), "Cargo config");

	requireVersion(wire, field(openApi, "info", "version"), "OpenAPI info.version");
	requireVersion(
		config,
		showContract(contractVersion(field(ts, "config"), "TS config")),
		"Embedded TS config",
	);
	requireVersion(
		config,
		showContract(contractVersion(splitConfig, "Split config")),
		"Split config",
	);

	const requirement = wireRequirement(field(ts, "wire"), "TS wire");
	if (requirement.epoch !== wire.epoch || requirement.revision > wire.revision) {
		throw new Error(
			`TS requires wire ${showContract(requirement)} but Rust provides ${showContract(wire)}.`,
		);
	}

	const constants = read(`${core}contracts.rs`);
	for (const [name, version] of [
		["WIRE", wire],
		["CONFIG", config],
	] as const) {
		const declaration = new RegExp(
			`pub const ${name}: ContractVersion = ContractVersion \\{\\s+epoch: ${version.epoch},\\s+revision: ${version.revision},\\s+\\};`,
		);
		if (!declaration.test(constants)) {
			throw new Error(`underlay_core::contracts::${name} must declare ${showContract(version)}.`);
		}
	}
	return {
		wire: { ...wire, sha256: digest(wireArtifacts(openApi)) },
		config: { ...config, sha256: digest(configArtifacts()) },
	};
}

function git(...args: string[]): string {
	return execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
}

function gitSucceeds(...args: string[]): boolean {
	return spawnSync("git", args, { stdio: "ignore" }).status === 0;
}

function comparisonBase(explicit?: string): string {
	if (explicit !== undefined)
		return git("rev-parse", "--verify", "--end-of-options", `${explicit}^{commit}`);

	const eventName = process.env.GITHUB_EVENT_NAME;
	// A feature branch can revise a contract change before it reaches the PR base.
	const releaseBranchPush =
		eventName === "push" &&
		/^refs\/heads\/(?:main|(?:rust|ts)\/\d+\.\d+)$/.test(process.env.GITHUB_REF ?? "");
	if (eventName === "pull_request" || eventName === "pull_request_target" || releaseBranchPush) {
		const eventPath = process.env.GITHUB_EVENT_PATH;
		if (!eventPath)
			throw new Error("GITHUB_EVENT_PATH is required to find the contracts comparison base.");
		const event: unknown = JSON.parse(read(eventPath));
		const base = releaseBranchPush
			? field(event, "before")
			: field(event, "pull_request", "base", "sha");
		if (typeof base !== "string" || !/^[a-f0-9]{40}$/.test(base)) {
			throw new Error("GitHub event does not provide a valid contracts comparison SHA.");
		}
		// A new release branch has no previous tip. Existing PRs and release branches
		// must compare against the event base even on a shallow checkout.
		if (!/^0+$/.test(base)) {
			if (!gitSucceeds("cat-file", "-e", `${base}^{commit}`))
				git("fetch", "--no-tags", "--depth=1", "origin", base);
			return base;
		}
	}

	const branch = git("branch", "--show-current");
	const upstream = /^(rust|ts)\//.test(branch) ? `origin/${branch}` : "origin/main";
	return gitSucceeds("merge-base", "HEAD", upstream) ? git("merge-base", "HEAD", upstream) : "HEAD";
}

function validateTransition(current: ReturnType<typeof currentContracts>, base: string): void {
	if (!git("ls-tree", base, "--", lockPath)) return; // First adoption of the lock.
	const previous: unknown = JSON.parse(git("show", `${base}:${lockPath}`));
	for (const name of domains) {
		const entry = field(previous, name);
		const oldVersion = contractVersion(entry, `Base ${name}`);
		const next = current[name];
		const versionChanged = showContract(next) !== showContract(oldVersion);
		if (
			next.epoch < oldVersion.epoch ||
			(next.epoch === oldVersion.epoch && next.revision < oldVersion.revision)
		) {
			throw new Error(
				`${name} contract version went backwards from ${showContract(oldVersion)} to ${showContract(next)}.`,
			);
		}
		if (next.sha256 !== field(entry, "sha256") && !versionChanged) {
			throw new Error(
				`${name} artifacts changed at ${showContract(next)}. Bump the ${name} revision for an additive change or its epoch for a breaking change.`,
			);
		}
		if (next.epoch > oldVersion.epoch && next.revision !== 0) {
			throw new Error(`${name} contract must start at revision 0 when its epoch increases.`);
		}
	}
}

function main(): void {
	const args = process.argv.slice(2);
	const write = args[0] === "--write-lock";
	if (write) args.shift();
	let base: string | undefined;
	if (args.length === 2 && args[0] === "--base") {
		base = args[1];
	} else if (args.length !== 0) {
		throw new Error("Usage: effigy check:contracts -- [--write-lock] [--base <commit>]");
	}
	const current = currentContracts();
	validateTransition(current, comparisonBase(base));

	const expected = JSON.stringify(current, null, "\t") + "\n";
	if (write) {
		writeFileSync(lockPath, expected);
	} else if (!existsSync(lockPath) || read(lockPath) !== expected) {
		throw new Error(
			`${lockPath} is stale. Refresh it with effigy check:contracts -- --write-lock and commit it with the declaration changes.`,
		);
	}
	console.log(
		`Underlay contracts: wire ${showContract(current.wire)}, config ${showContract(current.config)}.`,
	);
}

try {
	main();
} catch (error) {
	console.error(error instanceof Error ? error.message : String(error));
	process.exitCode = 1;
}
