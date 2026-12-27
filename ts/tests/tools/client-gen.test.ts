import { execFileSync, spawnSync } from "node:child_process";
import {
	cpSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { parse, stringify } from "yaml";
import {
	generateClient,
	runClientGenerator,
	type GenerationOptions,
} from "../../src/tools/client-gen/index.js";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const fixture = readFileSync(
	new URL("../fixtures/client-gen/openapi.yaml", import.meta.url),
	"utf8",
);
const sharedEnvelopes = parse(
	readFileSync(
		new URL("../../../contracts/openapi/underlay.openapi.yaml", import.meta.url),
		"utf8",
	),
).components.schemas;
const config: GenerationOptions = {
	include: { tags: ["widgets"], pathPrefixes: ["/public"], operationIds: ["weakRoute"] },
	exclude: { operationIds: ["weakRoute"] },
	credentials: { featuredWidget: "omit" },
	csrf: { createWidget: "fresh", deleteWidget: false },
	cache: { getWidget: { tags: ["widgets"], ttlMs: 1000 } },
	invalidates: { deleteWidget: ["widgets"], createWidget: ["widgets"] },
	renames: { listPublicWidgets: { name: "list", domain: "public catalog" } },
};
const scratch: string[] = [];

function workspace() {
	const cwd = mkdtempSync(
		join(process.env.NUCLEUS_TEST_TMPDIR ?? tmpdir(), "underlay-client-gen-"),
	);
	scratch.push(cwd);
	return cwd;
}

afterEach(() => {
	for (const cwd of scratch.splice(0)) rmSync(cwd, { recursive: true, force: true });
});

describe("OpenAPI client generator", () => {
	it("matches the golden client and emits the same files regardless of endpoint order", async () => {
		const spec = parse(fixture);
		const files = await generateClient(spec, config);
		expect(Object.fromEntries(files)).toMatchSnapshot();
		spec.paths = Object.fromEntries(Object.entries(spec.paths).reverse());
		expect(await generateClient(spec, config)).toEqual(files);
	});

	it("emits domain-local operation descriptors and composes the aggregate map", async () => {
		const files = await generateClient(parse(fixture), config);
		const widgets = files.get("domains/widgets.generated.ts")!;
		const publicCatalog = files.get("domains/public-catalog.generated.ts")!;
		const publicDomain = files.get("domains/public.generated.ts")!;
		for (const [name, source] of [
			["widgets", widgets],
			["public-catalog", publicCatalog],
			["public", publicDomain],
		] as const) {
			expect(source, name).not.toContain("operations.generated");
		}
		for (const id of ["browseWidgets", "createWidget", "deleteWidget", "getWidget"]) {
			expect(widgets).toContain(`[${JSON.stringify(id)}]`);
		}
		for (const other of ["featuredWidget", "listPublicWidgets"]) {
			expect(widgets).not.toContain(other);
		}
		expect(publicCatalog).toContain('["listPublicWidgets"]');
		expect(publicCatalog).not.toContain("browseWidgets");
		expect(publicCatalog).not.toContain("featuredWidget");
		expect(publicDomain).toContain('["featuredWidget"]');
		expect(publicDomain).not.toContain("browseWidgets");
		expect(publicDomain).not.toContain("listPublicWidgets");

		const helpers = files.get("helpers.generated.ts")!;
		expect(helpers).toContain("export function operationPath");
		expect(helpers).toContain("export function operationOptions");
		expect(helpers).not.toContain("OperationDescriptor");
		for (const id of [
			"browseWidgets",
			"createWidget",
			"deleteWidget",
			"featuredWidget",
			"getWidget",
			"listPublicWidgets",
		]) {
			expect(helpers).not.toContain(id);
		}

		const aggregate = files.get("operations.generated.ts")!;
		expect(aggregate).toContain("export const operations = {");
		for (const domain of ["public", "public-catalog", "widgets"]) {
			expect(aggregate).toContain(`./domains/${domain}.generated.js`);
		}
		expect(files.get("index.generated.ts")).toContain(
			'export { operations } from "./operations.generated.js";',
		);
	});

	it("omits transport-managed headers from generated inputs unless the config overrides the list", async () => {
		const spec = parse(fixture);
		const managed = [
			{ name: "X-Api-Version", in: "header", schema: { type: "string" } },
			{ name: "if-match", in: "header", schema: { type: "string" } },
			{ name: "X-Request-Id", in: "header", schema: { type: "string" } },
			{ name: "IF-NONE-MATCH", in: "header", schema: { type: "string" } },
			{ name: "Idempotency-Key", in: "header", schema: { type: "string" } },
			{ name: "X-CSRF-Token", in: "header", schema: { type: "string" } },
		];
		spec.paths["/widgets/{widget_id}"].get.parameters.push(...managed);
		spec.paths["/widgets/{widget_id}"].delete.parameters = [
			{ name: "If-Match", in: "header", required: true, schema: { type: "string" } },
			{ name: "X-Api-Version", in: "header", schema: { type: "string" } },
		];
		const files = await generateClient(spec, config);
		const types = files.get("types.generated.ts")!;
		const widgets = files.get("domains/widgets.generated.ts")!;
		const inputFor = (source: string, id: string) =>
			source.slice(
				source.indexOf(`${id}: {`),
				source.indexOf("response:", source.indexOf(`${id}: {`)),
			);
		const getInput = inputFor(types, "getWidget");
		expect(getInput).toContain('"X-Workspace"');
		expect(getInput).toContain('"X-View"');
		for (const header of managed)
			expect(getInput.toLowerCase()).not.toContain(header.name.toLowerCase());
		// Remaining headers are still serialised from input.headers.
		expect(widgets).toContain('[["X-View",false],["X-Workspace",false]]');

		// A delete whose only headers were transport-managed has no `headers` field or header helper call.
		const deleteInput = inputFor(types, "deleteWidget");
		expect(deleteInput).not.toContain("headers");
		const deleteCommand = widgets.slice(widgets.indexOf('async ["deleteWidget"]'));
		expect(deleteCommand.slice(0, deleteCommand.indexOf("},"))).not.toContain("operationOptions");

		const kept = await generateClient(spec, { ...config, transportManagedHeaders: [] });
		const keptTypes = kept.get("types.generated.ts")!;
		expect(inputFor(keptTypes, "deleteWidget")).toContain("headers");
		expect(inputFor(keptTypes, "deleteWidget")).toContain('"If-Match"');
		expect(inputFor(keptTypes, "getWidget").toLowerCase()).toContain("x-api-version");

		const custom = await generateClient(spec, {
			...config,
			transportManagedHeaders: ["x-workspace"],
		});
		const customInput = inputFor(custom.get("types.generated.ts")!, "getWidget");
		expect(customInput).not.toContain('"X-Workspace"');
		expect(customInput).toContain('"X-View"');
		expect(customInput.toLowerCase()).toContain("if-match");

		await expect(
			generateClient(spec, { ...config, transportManagedHeaders: "If-Match" as never }),
		).rejects.toThrow(/transportManagedHeaders must be an array/);
	});

	it("emits identifier-safe aggregate aliases for digit-leading domains", async () => {
		const spec = parse(fixture);
		spec.paths["/public/featured"].get.tags = ["2fa"];
		const files = await generateClient(spec, config);
		expect(files.has("domains/2fa.generated.ts")).toBe(true);
		const aggregate = files.get("operations.generated.ts")!;
		const aliases = [...aggregate.matchAll(/import \{ operations as (\S+) \}/g)].map(
			(match) => match[1],
		);
		expect(aliases).toHaveLength(3);
		for (const alias of aliases) {
			expect(alias).toMatch(/^[A-Za-z_$][A-Za-z0-9_$]*$/);
		}
		expect(aliases).toContain("domain2faOperations");
		expect(aggregate).toContain(
			'import { operations as domain2faOperations } from "./domains/2fa.generated.js";',
		);
		expect(aggregate).toContain("...domain2faOperations,");
	});

	it("reports contract 032 errors, including untyped envelope payloads, with a per-operation escape", async () => {
		const spec = parse(fixture);
		await expect(generateClient(spec)).rejects.toThrow(
			/Contract 032.*GET \/internal.*weakRoute.*response 200.*allowUntyped/,
		);
		await expect(generateClient(spec, { allowUntyped: ["weakRoute"] })).resolves.toBeInstanceOf(
			Map,
		);
		spec.components.schemas.SingleResponse_Widget.properties.data = { type: "object" };
		await expect(generateClient(spec, config)).rejects.toThrow(/Contract 032.*createWidget/);
	});

	it("accepts fully typed response unions and diagnoses untyped page items", async () => {
		const spec = parse(fixture);
		spec.paths["/internal"].get.responses["200"].content["application/json"].schema = {
			oneOf: [{ type: "integer" }, { type: "string" }],
		};
		await expect(generateClient(spec)).resolves.toBeInstanceOf(Map);
		spec.components.schemas.PageList_Widget.properties.data.items = {};
		await expect(generateClient(spec)).rejects.toThrow(/Contract 032.*browseWidgets/);
	});

	it("honors explicit envelope modes on schemas with paging fields", async () => {
		const spec = parse(fixture);
		const media = spec.paths["/public/featured"].get.responses["200"].content["application/json"];
		media.schema = {
			type: "object",
			required: ["data", "total"],
			properties: {
				total: { type: "integer" },
				data: {
					type: "object",
					required: ["count"],
					properties: { count: { type: "integer" } },
				},
			},
		};
		const single = await generateClient(spec, {
			...config,
			envelopes: { featuredWidget: "single" },
		});
		expect(single.get("domains/public.generated.ts")).toContain(")).data;");

		media.schema.properties.data = { type: "object" };
		const raw = await generateClient(spec, { ...config, envelopes: { featuredWidget: "raw" } });
		expect(raw.get("domains/public.generated.ts")).not.toContain(")).data;");
		await expect(
			generateClient(spec, { ...config, envelopes: { featuredWidget: "page" } }),
		).rejects.toThrow(/Contract 032.*featuredWidget/);

		media.schema.required = ["total"];
		await expect(
			generateClient(spec, { ...config, envelopes: { featuredWidget: "single" } }),
		).rejects.toThrow("a single/list response envelope must declare a required data field");
	});

	it("overrides named wire schemas throughout inputs and responses without changing the source", async () => {
		const spec = parse(fixture);
		const files = await generateClient(spec, {
			...config,
			schemaOverrides: {
				Widget: {
					type: "object",
					properties: { replaced_id: { type: "string" } },
					required: ["replaced_id"],
				},
			},
		});
		const types = files.get("types.generated.ts");
		expect(types).toContain("replaced_id: string");
		expect(types).toContain('data: components["schemas"]["Widget"][]');
		expect(types).not.toContain("display_name: string;\n            widget_id: number;");
		expect(spec.components.schemas.Widget.properties.widget_id.type).toBe("integer");
		await expect(
			generateClient(spec, { ...config, schemaOverrides: { Unknown: { type: "string" } } }),
		).rejects.toThrow("Unknown schema override: Unknown");
	});

	it("checks a clean fixture checkout for drift without writing or removing any files", async () => {
		const cwd = workspace();
		const git = (...args: string[]) => execFileSync("git", args, { cwd, encoding: "utf8" });
		const cli = (...args: string[]) =>
			spawnSync(
				"bun",
				[join(root, "ts/bin/underlay-generate-client.ts"), "--config", "client.json", ...args],
				{ cwd, encoding: "utf8" },
			);
		writeFileSync(join(cwd, "api.yaml"), fixture);
		writeFileSync(
			join(cwd, "client.json"),
			JSON.stringify({ ...config, input: "api.yaml", outputDir: "generated" }),
		);
		git("init", "-q");
		git("add", ".");
		const commit = () =>
			git(
				"-c",
				"user.name=Fixture",
				"-c",
				"user.email=fixture@example.test",
				"-c",
				"core.hooksPath=/dev/null",
				"commit",
				"-qm",
				"fixture",
			);
		commit();
		expect(cli("--check")).toMatchObject({
			status: 1,
			stderr: expect.stringContaining("Missing or changed:"),
		});
		expect(existsSync(join(cwd, "generated"))).toBe(false);
		expect(git("status", "--porcelain")).toBe("");

		expect(cli()).toMatchObject({ status: 0, stderr: "" });
		git("add", ".");
		commit();
		const operations = join(cwd, "generated/operations.generated.ts");
		const before = statSync(operations).mtimeMs;
		expect(cli("--check")).toMatchObject({ status: 0, stderr: "" });
		expect(statSync(operations).mtimeMs).toBe(before);

		writeFileSync(
			join(cwd, "client.json"),
			JSON.stringify({
				...config,
				include: { tags: ["widgets"] },
				input: "api.yaml",
				outputDir: "generated",
			}),
		);
		git("add", ".");
		commit();
		const stale = join(cwd, "generated/domains/public-catalog.generated.ts");
		expect(cli("--check")).toMatchObject({
			status: 1,
			stderr: expect.stringContaining("Stale: domains/public-catalog.generated.ts"),
		});
		expect(existsSync(stale)).toBe(true);
		expect(git("status", "--porcelain")).toBe("");
		expect(cli()).toMatchObject({ status: 0, stderr: "" });
		expect(existsSync(stale)).toBe(false);
	});

	it("typechecks and executes generated commands with the actual transport and no Svelte dependencies", async () => {
		const cwd = workspace();
		const document = { ...parse(fixture), openapi: "3.0.3" };
		const schemas = document.components.schemas;
		for (const [base, specialized] of [
			["SingleResponse", "SingleResponse_Widget"],
			["ListResponse", "ListResponse_Widget"],
			["PagedListResponse", "PageList_Widget"],
		]) {
			const { required, ...refinement } = schemas[specialized];
			schemas[base] = sharedEnvelopes[base];
			schemas[specialized] = {
				allOf: [
					{ $ref: `#/components/schemas/${base}` },
					{ ...refinement, required: required.filter((name: string) => name !== "data") },
				],
			};
		}
		// Exercise page inference through allOf alone and an explicit list mode.
		document.paths["/widgets"].get.responses["200"].content["application/json"].schema =
			schemas.PageList_Widget;
		document.paths["/public/widgets"].get.responses["200"].content["application/json"].schema =
			schemas.ListResponse_Widget;
		writeFileSync(join(cwd, "api.json"), JSON.stringify(document));
		writeFileSync(
			join(cwd, "client.yaml"),
			stringify({
				...config,
				input: "api.json",
				outputDir: "generated",
				envelopes: { listPublicWidgets: "list" },
				schemaOverrides: {
					Widget: {
						...document.components.schemas.Widget,
						properties: {
							...document.components.schemas.Widget.properties,
							widget_id: { type: "string" },
						},
					},
				},
			}),
		);
		await runClientGenerator(join(cwd, "client.yaml"));

		const packageDir = join(cwd, "node_modules/@inflatable-cookie/underlay");
		mkdirSync(join(packageDir, "ts"), { recursive: true });
		cpSync(join(root, "package.json"), join(packageDir, "package.json"));
		cpSync(join(root, "ts/src"), join(packageDir, "ts/src"), { recursive: true });
		expect(existsSync(join(cwd, "node_modules/@sveltejs/kit"))).toBe(false);
		writeFileSync(join(cwd, "package.json"), '{"type":"module"}');
		writeFileSync(
			join(cwd, "tsconfig.json"),
			JSON.stringify({
				compilerOptions: {
					target: "ES2022",
					module: "ESNext",
					moduleResolution: "Bundler",
					lib: ["ES2022", "DOM", "DOM.Iterable"],
					types: [],
					strict: true,
					noEmit: true,
				},
				include: ["proof.ts"],
			}),
		);
		writeFileSync(
			join(cwd, "proof.ts"),
			readFileSync(new URL("../fixtures/client-gen/proof.ts.txt", import.meta.url)),
		);
		const typecheck = spawnSync(
			process.execPath,
			[join(root, "node_modules/typescript/bin/tsc"), "--noEmit", "-p", "tsconfig.json"],
			{ cwd, encoding: "utf8" },
		);
		expect(typecheck.status, typecheck.stdout + typecheck.stderr).toBe(0);
		const proof = spawnSync("bun", ["proof.ts"], { cwd, encoding: "utf8" });
		expect(proof.status, proof.stdout + proof.stderr).toBe(0);
	}, 15000);
});
