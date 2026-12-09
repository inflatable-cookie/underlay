import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { contractVersion, field, showContract, wireRequirement } from "../contract-versions.js";

const jsPackages = ["underlay", "underlay-config"] as const;

function cargoManifest(root: string, requested?: string): string {
	if (requested !== undefined) return path.resolve(root, requested);
	const manifest = path.join(root, "Cargo.toml");
	if (existsSync(manifest)) return manifest;

	const apps = path.join(root, "apps");
	const candidates = existsSync(apps)
		? readdirSync(apps)
				.map((app) => path.join(apps, app, "Cargo.toml"))
				.filter((file) => existsSync(file))
		: [];
	if (candidates.length === 1) return candidates[0];
	throw new Error(
		`Found ${candidates.length} Cargo manifests under apps/. Run --check-contracts with --manifest-path pointing to the Rust workspace's Cargo.toml.`,
	);
}

function cargoMetadata(cwd: string, manifest: string, ...args: string[]): unknown {
	const command = process.env.CARGO || "cargo";
	return JSON.parse(
		execFileSync(
			command,
			["metadata", "--format-version", "1", "--locked", "--manifest-path", manifest, ...args],
			{
				cwd,
				encoding: "utf8",
				maxBuffer: 32 * 1024 * 1024,
				stdio: ["ignore", "pipe", "pipe"],
			},
		),
	);
}

function rustContracts(manifest: string): unknown {
	const cwd = path.dirname(manifest);
	const packages = field(cargoMetadata(cwd, manifest), "packages");
	if (!Array.isArray(packages)) throw new Error("Cargo metadata did not include a package list.");

	const sources = new Map<string, string>();
	for (const pkg of packages) {
		const name = field(pkg, "name");
		const source = field(pkg, "source");
		const depManifest = field(pkg, "manifest_path");
		if (
			typeof name === "string" &&
			name.startsWith("underlay-") &&
			typeof source === "string" &&
			source.startsWith("git+") &&
			typeof depManifest === "string"
		) {
			sources.set(source, depManifest);
		}
	}
	if (sources.size !== 1) {
		throw new Error(
			`Expected one locked Underlay Git source in Cargo metadata. Found ${sources.size}.`,
		);
	}
	const [dependencyManifest] = sources.values();
	const workspace = cargoMetadata(cwd, dependencyManifest, "--no-deps");
	const contracts = field(workspace, "metadata", "underlay", "contracts");
	if (!contracts) {
		throw new Error(
			"The locked Rust Underlay release has no contract declarations. Use a rust-v release.",
		);
	}
	return contracts;
}

export function checkInstalledContracts(root: string, requestedManifest?: string): string[] {
	const installed = jsPackages.flatMap((name) => {
		const file = path.join(root, "node_modules", "@inflatable-cookie", name, "package.json");
		return existsSync(file) ? [{ name, manifest: JSON.parse(readFileSync(file, "utf8")) }] : [];
	});
	if (installed.length === 0) {
		throw new Error(
			"Install @inflatable-cookie/underlay or @inflatable-cookie/underlay-config in the workspace root.",
		);
	}
	const rust = rustContracts(cargoManifest(root, requestedManifest));

	return installed.flatMap(({ name, manifest }) => {
		const label = `@inflatable-cookie/${name}`;
		const declarations = field(manifest, "underlay", "contracts");
		if (!declarations) {
			throw new Error(`${label} has no contract declarations. Use a ts-v or config-v release.`);
		}
		const reports: string[] = [];
		if (name === "underlay") {
			const required = wireRequirement(field(declarations, "wire"), `${label} wire`);
			const provided = contractVersion(field(rust, "wire"), "Rust wire");
			if (provided.epoch !== required.epoch || provided.revision < required.revision) {
				throw new Error(
					`${label} requires wire ${showContract(required)} or later in epoch ${required.epoch}, but Rust provides ${showContract(provided)}.`,
				);
			}
			reports.push(
				`${label} requires wire ${showContract(required)} and Rust provides ${showContract(provided)}.`,
			);
		}

		const configDeclaration = field(declarations, "config");
		if (name === "underlay-config" || configDeclaration !== undefined) {
			const config = contractVersion(configDeclaration, `${label} config`);
			const rustConfig = contractVersion(field(rust, "config"), "Rust config");
			if (rustConfig.epoch !== config.epoch) {
				throw new Error(
					`${label} config ${showContract(config)} is incompatible with Rust config ${showContract(rustConfig)} (epochs differ).`,
				);
			}
			reports.push(
				`${label} config ${showContract(config)} is compatible with Rust config ${showContract(rustConfig)}.`,
			);
		}
		return reports;
	});
}
