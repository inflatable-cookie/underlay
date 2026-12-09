import {
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	readdirSync,
	rmSync,
	statSync,
	utimesSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
	ConfigLoadError,
	generatePublicConfig,
	loadConfig,
	readDottedValue,
	resolveServerApiBaseUrl,
	type Service,
} from "../../config/index.js";

const roots: string[] = [];

function createProject(files: Record<string, readonly string[]>): string {
	const root = mkdtempSync(join(tmpdir(), "underlay-config-"));
	roots.push(root);
	mkdirSync(join(root, "config"));
	for (const [name, lines] of Object.entries(files)) {
		writeFileSync(join(root, "config", name), lines.join("\n"));
	}
	return root;
}

afterEach(() => {
	for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true });
	vi.restoreAllMocks();
});

interface FixtureCase {
	name: string;
	files: Record<string, string[]>;
	env: NodeJS.ProcessEnv;
	require?: Service[];
	expect: {
		envName?: string;
		env?: string;
		values?: Record<string, unknown>;
		unset?: string[];
		errors?: string[];
		warnings?: string[];
	};
}

const fixtureDir = fileURLToPath(new URL("../../config/fixtures/", import.meta.url));
for (const file of readdirSync(fixtureDir).filter((name) => name.endsWith(".json"))) {
	const { cases }: { cases: FixtureCase[] } = JSON.parse(
		readFileSync(join(fixtureDir, file), "utf8"),
	);
	if (!cases.length) throw new Error(`No fixtures in ${file}`);

	describe(file, () => {
		for (const fixture of cases) {
			it(fixture.name, () => {
				const projectRoot = createProject(fixture.files);
				const stderr = vi.spyOn(console, "warn").mockImplementation(() => {});
				let warnings: readonly string[];
				try {
					const loaded = loadConfig({ projectRoot, env: fixture.env, require: fixture.require });
					expect(fixture.expect.errors ?? []).toEqual([]);
					if (fixture.expect.env) expect(loaded.env).toBe(fixture.expect.env);
					if (fixture.expect.envName) expect(loaded.envName).toBe(fixture.expect.envName);
					for (const [path, value] of Object.entries(fixture.expect.values ?? {})) {
						expect(readDottedValue(loaded.config, path), path).toEqual(value);
					}
					for (const path of fixture.expect.unset ?? []) {
						expect(readDottedValue(loaded.config, path), path).toBeUndefined();
					}
					warnings = loaded.warnings;
				} catch (cause) {
					if (!(cause instanceof ConfigLoadError)) throw cause;
					expect(cause.issues.map(({ subject }) => subject)).toEqual(fixture.expect.errors ?? []);
					warnings = cause.warnings;
				}
				expect(warnings).toHaveLength((fixture.expect.warnings ?? []).length);
				for (const part of fixture.expect.warnings ?? []) {
					expect(warnings).toEqual(expect.arrayContaining([expect.stringContaining(part)]));
				}
				expect(stderr.mock.calls.flat()).toEqual(warnings);
			});
		}
	});
}

const browserConfig = [
	"[app]",
	'namespaces = ["shop"]',
	'profile_roles = ["api", "front", "admin"]',
	"[app.urls]",
	'api_base_url = "https://api.site.test/v1"',
	'front_url = "https://site.test"',
	'admin_url = "https://admin.site.test"',
	'api_version = "2026-01-01"',
	"[shop.support]",
	'url = "https://support.site.test"',
	'token = "fixture-token"',
	"[services.postgres]",
	'url = "postgres://fixture-user:fixture-password@localhost/db"',
	"[observability.error_tracking]",
	'adapter = "example"',
	'public_ingest = "https://site.test/errors"',
	'connect_origin = "https://site.test"',
	'public_auth = "browser-id"',
	'release = "rev1"',
];

const profileEnv = {
	ENVIRONMENT: "effigy",
	EFFIGY_PROFILE_API_PUBLIC_URL: "https://api.worktree.test",
	EFFIGY_PROFILE_FRONT_PUBLIC_URL: "https://worktree.test",
	EFFIGY_PROFILE_ADMIN_PUBLIC_URL: "https://admin.worktree.test",
};

describe("generatePublicConfig", () => {
	it("defaults to no required services and forwards explicit requirements", () => {
		const projectRoot = createProject({
			"default.toml": ["[services.postgres]", 'pooling = "transaction"'],
			"uat.toml": [],
		});
		const options = { projectRoot, env: { ENVIRONMENT: "uat" }, output: "generated.ts" };
		expect(() => generatePublicConfig(options)).not.toThrow();
		expect(() => generatePublicConfig({ ...options, require: ["Postgres"] })).toThrow(
			"MIGRATION_DATABASE_URL",
		);
	});

	it("writes the declared static config and only rewrites it when values change", async () => {
		const projectRoot = createProject({ "default.toml": browserConfig });
		const output = "src/generated.ts";
		const options = {
			projectRoot,
			output,
			fields: {
				supportUrl: { key: "shop.support.url" },
				missing: { key: "shop.support.missing", optional: true },
			},
			env: { ...profileEnv, ENVIRONMENT: "test" },
		};
		const values = generatePublicConfig(options);
		const path = join(projectRoot, output);
		const generated = await import(pathToFileURL(path).href);
		expect(generated.publicApiConfig).toEqual({
			environment: "test",
			baseUrl: "https://api.site.test/v1",
			apiVersion: "2026-01-01",
			frontUrl: "https://site.test",
			adminUrl: "https://admin.site.test",
			supportUrl: "https://support.site.test",
			missing: null,
		});
		expect(values).toEqual(generated.publicApiConfig);
		const contents = readFileSync(path, "utf8");
		expect(contents).not.toMatch(/fixture-password|fixture-token|errorTracking|browser-id/);

		const fixedTime = new Date("2025-01-01T00:00:00Z");
		utimesSync(path, fixedTime, fixedTime);
		generatePublicConfig(options);
		expect(statSync(path).mtime).toEqual(fixedTime);
		generatePublicConfig({ ...options, env: profileEnv });
		expect(readFileSync(path, "utf8")).toContain("https://api.worktree.test/v1");
		expect(statSync(path).mtime).not.toEqual(fixedTime);
		expect(readdirSync(dirname(path))).toEqual(["generated.ts"]);
	});

	it("generates SSR public endpoints and tracking fields separately from the runtime API target", () => {
		const projectRoot = createProject({ "default.toml": browserConfig });
		const output = join(projectRoot, "generated.ts");
		const env = {
			...profileEnv,
			INTERNAL_API_URL: "http://127.0.0.1:12345",
			ERROR_TRACKING_AUTH: "private-auth",
		};
		const values = generatePublicConfig({ projectRoot, output, env, include: ["errorTracking"] });
		expect(values).toEqual({
			environment: "effigy",
			baseUrl: "https://api.worktree.test/v1",
			apiVersion: "2026-01-01",
			frontUrl: "https://worktree.test",
			adminUrl: "https://admin.worktree.test",
			errorTrackingAdapter: "example",
			errorTrackingIngest: "https://worktree.test/errors",
			errorTrackingConnectOrigin: "https://worktree.test",
			errorTrackingPublicAuth: "browser-id",
			release: "rev1",
		});
		const target = resolveServerApiBaseUrl({
			env,
			urlKey: "INTERNAL_API_URL",
			hostPortKey: "INTERNAL_API_HOSTPORT",
			allowProfile: true,
		});
		expect(target).toBe("http://127.0.0.1:12345");
		expect(readFileSync(output, "utf8")).not.toMatch(/12345|private-auth/);
	});

	it("refuses partial or malformed profile URLs before writing", () => {
		const projectRoot = createProject({ "default.toml": browserConfig });
		const output = join(projectRoot, "generated.ts");
		expect(() =>
			generatePublicConfig({
				projectRoot,
				output,
				env: { ...profileEnv, EFFIGY_PROFILE_ADMIN_PUBLIC_URL: "" },
			}),
		).toThrow(/EFFIGY_PROFILE_ADMIN_PUBLIC_URL.*arrive together/);
		expect(() =>
			generatePublicConfig({
				projectRoot,
				output,
				env: { ...profileEnv, EFFIGY_PROFILE_ADMIN_PUBLIC_URL: "https://admin.worktree.test/path" },
			}),
		).toThrow(/EFFIGY_PROFILE_ADMIN_PUBLIC_URL.*https origin/);
		expect(existsSync(output)).toBe(false);
	});

	it.each([
		"services.postgres.url",
		"services.postgres",
		"services.s3.secret_access_key",
		"shop.support.token",
		"observability.error_tracking.auth",
	])("refuses secret path %s even when the field is optional", (key) => {
		const projectRoot = createProject({ "default.toml": browserConfig });
		const output = join(projectRoot, "generated.ts");
		expect(() =>
			generatePublicConfig({
				projectRoot,
				output,
				env: { ENVIRONMENT: "test" },
				fields: { exposed: { key, optional: true } },
				secretPaths: ["shop.support.token"],
			}),
		).toThrow(/Secret config path/);
		expect(existsSync(output)).toBe(false);
	});

	it("refuses table or array-of-table projections that widen the allowlist", () => {
		const projectRoot = createProject({
			"default.toml": [...browserConfig, "[[shop.accounts]]", 'token = "opaque"'],
		});
		const output = join(projectRoot, "generated.ts");
		for (const key of ["shop.support", "shop.accounts"]) {
			expect(() =>
				generatePublicConfig({
					projectRoot,
					output,
					env: { ENVIRONMENT: "test" },
					fields: { exposed: { key } },
				}),
			).toThrow(/must be a scalar or list of scalars/);
		}
		expect(existsSync(output)).toBe(false);
	});
});

describe("resolveServerApiBaseUrl", () => {
	const options = {
		urlKey: "API_URL",
		hostPortKey: "API_HOSTPORT",
		allowProfile: true,
	};
	it("applies precedence, with Effigy profile URLs gated by the runtime environment", () => {
		const env = {
			...profileEnv,
			API_URL: " https://explicit.test/api ",
			API_HOSTPORT: "[::1]:41000",
		};
		const devFallback = "http://127.0.0.1:41001";
		expect(resolveServerApiBaseUrl({ ...options, env, devFallback })).toBe(
			"https://explicit.test/api",
		);
		expect(resolveServerApiBaseUrl({ ...options, env: { ...env, API_URL: "" }, devFallback })).toBe(
			"https://api.worktree.test",
		);
		expect(
			resolveServerApiBaseUrl({
				...options,
				env: { ...env, API_URL: "", ENVIRONMENT: "production" },
				devFallback,
			}),
		).toBe("http://[::1]:41000");
		expect(
			resolveServerApiBaseUrl({ ...options, env: profileEnv, allowProfile: false, devFallback }),
		).toBe(devFallback);
		expect(() => resolveServerApiBaseUrl({ ...options, env: {} })).toThrow(
			/Set API_URL or API_HOSTPORT/,
		);
	});
	it("rejects a malformed higher-priority target", () => {
		expect(() =>
			resolveServerApiBaseUrl({
				...options,
				env: { ...profileEnv, API_URL: "/relative", API_HOSTPORT: "localhost:41000" },
			}),
		).toThrow(/API_URL.*absolute/);
		expect(() =>
			resolveServerApiBaseUrl({
				...options,
				env: { API_HOSTPORT: "localhost:41000/path" },
			}),
		).toThrow(/API_HOSTPORT.*host:port/);
	});
});

it("refuses a deployed file secret even when an overlay or env binding would replace it", () => {
	const projectRoot = createProject({
		"default.toml": ["[services.postgres]", 'url = "postgres://fixture:opaque@localhost/db"'],
		"dev.toml": ["[services.postgres]", 'url = ""'],
	});
	const load = () =>
		loadConfig({
			projectRoot,
			env: { ENVIRONMENT: "dev", DATABASE_URL: "postgres://db.test/main" },
		});
	expect(load).toThrow(/services.postgres.url.*secret set in default.toml/);
	expect(load).not.toThrow(/opaque/);
});

it("overlays single-variable envVarOverrides on top of env without replacing other keys", () => {
	const projectRoot = createProject({
		"default.toml": ["[server]", "port = 3000", 'host = "127.0.0.1"'],
	});
	const baseEnv = { ENVIRONMENT: "test", PORT: "4100", HOST: "0.0.0.0" };
	const overridden = loadConfig({
		projectRoot,
		env: baseEnv,
		envVarOverrides: { PORT: "4200" },
	});
	expect(readDottedValue(overridden.config, "server.port")).toBe(4200);
	expect(readDottedValue(overridden.config, "server.host")).toBe("0.0.0.0");

	const masked = loadConfig({
		projectRoot,
		env: baseEnv,
		envVarOverrides: { HOST: undefined },
	});
	expect(readDottedValue(masked.config, "server.port")).toBe(4100);
	expect(readDottedValue(masked.config, "server.host")).toBe("127.0.0.1");
});

it("exports ./config from root package.json pointing to ts/config/index.ts", () => {
	const pkgPath = fileURLToPath(new URL("../../../package.json", import.meta.url));
	const pkg = JSON.parse(readFileSync(pkgPath, "utf8")) as {
		exports: Record<string, { types?: string; default?: string }>;
	};
	expect(pkg.exports["./config"]).toEqual({
		types: "./ts/config/index.ts",
		default: "./ts/config/index.ts",
	});
});
