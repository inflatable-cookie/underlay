import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { describe, expect, it } from "vitest";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

interface PackageManifest {
	name: string;
	exports: Record<string, string | Record<string, string>>;
	peerDependencies?: Record<string, string>;
	peerDependenciesMeta?: Record<string, { optional?: boolean }>;
}

interface SpecifierRef {
	text: string;
	isTypeOnly: boolean;
}

interface KitHit {
	specifier: string;
	typeOnly: boolean;
	chain: string[];
}

const manifest = JSON.parse(
	fs.readFileSync(path.join(repoRoot, "package.json"), "utf8"),
) as PackageManifest;

const EXPECTED_SVELTEKIT_SUBPATHS: Record<string, { specifiers: string[]; typeOnly: boolean }> = {
	"./client": {
		specifiers: ["@sveltejs/kit", "@sveltejs/kit/hooks"],
		typeOnly: true,
	},
	"./client/navigation": {
		specifiers: ["$app/env", "$app/navigation"],
		typeOnly: false,
	},
	"./client/sveltekit": {
		specifiers: ["@sveltejs/kit", "@sveltejs/kit/hooks"],
		typeOnly: true,
	},
	"./patterns": {
		specifiers: ["$app/env", "$app/navigation", "$app/state"],
		typeOnly: false,
	},
	"./templates": {
		specifiers: ["$app/env", "$app/navigation", "$app/state"],
		typeOnly: false,
	},
};

function isSvelteKitSpecifier(specifier: string): boolean {
	return (
		specifier === "$app" ||
		specifier.startsWith("$app/") ||
		specifier === "@sveltejs/kit" ||
		specifier.startsWith("@sveltejs/kit/")
	);
}

const specifierCache = new Map<string, SpecifierRef[]>();

function extractSpecifiers(filePath: string): SpecifierRef[] {
	const cached = specifierCache.get(filePath);
	if (cached) return cached;
	const refs = parseSpecifiers(filePath);
	specifierCache.set(filePath, refs);
	return refs;
}

function parseSpecifiers(filePath: string): SpecifierRef[] {
	const code = fs.readFileSync(filePath, "utf8");
	const blocks = filePath.endsWith(".svelte")
		? [...code.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script>/gi)].map((match) => match[1])
		: [code];

	const refs: SpecifierRef[] = [];
	for (const block of blocks) {
		const source = ts.createSourceFile(
			filePath,
			block,
			ts.ScriptTarget.Latest,
			true,
			ts.ScriptKind.TS,
		);
		const visit = (node: ts.Node): void => {
			let specifier: ts.Node | undefined;
			let isTypeOnly = false;
			if (ts.isImportDeclaration(node)) {
				specifier = node.moduleSpecifier;
				isTypeOnly = Boolean(node.importClause?.isTypeOnly);
			} else if (ts.isExportDeclaration(node)) {
				specifier = node.moduleSpecifier;
				isTypeOnly = node.isTypeOnly;
			} else if (ts.isExternalModuleReference(node)) {
				specifier = node.expression;
			} else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) {
				specifier = node.argument.literal;
				isTypeOnly = true;
			} else if (
				ts.isCallExpression(node) &&
				(node.expression.kind === ts.SyntaxKind.ImportKeyword ||
					(ts.isIdentifier(node.expression) && node.expression.text === "require"))
			) {
				specifier = node.arguments[0];
			}
			if (specifier && ts.isStringLiteralLike(specifier)) {
				refs.push({ text: specifier.text, isTypeOnly });
			}
			ts.forEachChild(node, visit);
		};
		visit(source);
	}
	return refs;
}

function resolveSelfExport(specifier: string): string | null {
	if (!specifier.startsWith(`${manifest.name}/`)) return null;
	const subpath = `.${specifier.slice(manifest.name.length)}`;
	const entry = manifest.exports[subpath];
	if (typeof entry === "string") return path.join(repoRoot, entry);
	if (entry && typeof entry === "object") {
		const target = entry.svelte ?? entry.default ?? entry.types;
		return target ? path.join(repoRoot, target) : null;
	}
	return null;
}

const resolutionOptions: ts.CompilerOptions = {
	moduleResolution: ts.ModuleResolutionKind.Bundler,
	allowImportingTsExtensions: true,
};

function resolveLocal(fromFile: string, specifier: string): string | null {
	const selfTarget = resolveSelfExport(specifier);
	if (selfTarget) return selfTarget;
	if (!specifier.startsWith(".")) return null;

	const base = path.resolve(path.dirname(fromFile), specifier);
	if (fs.existsSync(base) && fs.statSync(base).isFile()) return base;
	if (fs.existsSync(`${base}.svelte`)) return `${base}.svelte`;

	const resolved = ts.resolveModuleName(
		specifier,
		fromFile,
		resolutionOptions,
		ts.sys,
	).resolvedModule;
	if (resolved) return resolved.resolvedFileName;

	for (const ext of [".ts", ".svelte.ts", "/index.ts", ".js", ".mts", ".cts"]) {
		if (fs.existsSync(base + ext)) return base + ext;
	}
	return null;
}

function entryTargets(entry: string | Record<string, string>): string[] {
	const raw = typeof entry === "string" ? [entry] : Object.values(entry);
	return [...new Set(raw.map((target) => path.join(repoRoot, target)))];
}

function traceSvelteKitImports(entryFile: string): {
	hits: KitHit[];
	unresolved: string[];
} {
	const visited = new Set<string>([entryFile]);
	const queue: Array<{ file: string; chain: string[]; viaTypeOnly: boolean }> = [
		{
			file: entryFile,
			chain: [path.relative(repoRoot, entryFile)],
			viaTypeOnly: false,
		},
	];
	const hits: KitHit[] = [];
	const unresolved: string[] = [];

	while (queue.length > 0) {
		const current = queue.shift()!;
		if (!/\.(?:[cm]?[jt]sx?|svelte)$/.test(current.file)) continue;
		for (const ref of extractSpecifiers(current.file)) {
			const typeOnly = current.viaTypeOnly || ref.isTypeOnly;
			if (isSvelteKitSpecifier(ref.text)) {
				hits.push({
					specifier: ref.text,
					typeOnly,
					chain: [...current.chain, ref.text],
				});
				continue;
			}
			if (ref.text.startsWith(".") || ref.text.startsWith(`${manifest.name}/`)) {
				const target = resolveLocal(current.file, ref.text);
				if (!target) {
					unresolved.push(`${path.relative(repoRoot, current.file)} -> ${ref.text}`);
					continue;
				}
				if (!visited.has(target)) {
					visited.add(target);
					queue.push({
						file: target,
						chain: [...current.chain, path.relative(repoRoot, target)],
						viaTypeOnly: typeOnly,
					});
				}
			}
		}
	}

	return { hits, unresolved };
}

describe("SvelteKit boundary across public subpaths", () => {
	it("marks @sveltejs/kit as an optional peer dependency", () => {
		expect(manifest.peerDependencies?.["@sveltejs/kit"]).toBe("^3.0.0");
		expect(manifest.peerDependenciesMeta?.["@sveltejs/kit"]?.optional).toBe(true);
	});

	it("exports createSerializedAutosave from runtime/forms and not from patterns", () => {
		const runtimeForms = fs.readFileSync(path.join(repoRoot, "ts/src/runtime/forms.ts"), "utf8");
		const patternsIndex = fs.readFileSync(path.join(repoRoot, "ts/src/patterns/index.ts"), "utf8");

		expect(runtimeForms).toContain("createSerializedAutosave");
		expect(runtimeForms).toContain("SerializedAutosave");
		expect(runtimeForms).toContain("SerializedAutosaveOptions");
		expect(patternsIndex).not.toContain("createSerializedAutosave");
	});

	it("keeps runtime/forms and every other non-SvelteKit subpath free of $app/* and @sveltejs/kit", () => {
		const actualKit: Record<string, { specifiers: string[]; typeOnly: boolean }> = {};
		const unresolvedAll: string[] = [];

		for (const [subpath, entry] of Object.entries(manifest.exports)) {
			const targets = entryTargets(entry);
			if (targets.every((target) => target.endsWith(".css"))) continue;

			const hitMap = new Map<string, boolean>();
			for (const target of targets) {
				const { hits, unresolved } = traceSvelteKitImports(target);
				unresolvedAll.push(...unresolved);
				for (const hit of hits) {
					const previous = hitMap.get(hit.specifier);
					hitMap.set(hit.specifier, previous === false ? false : hit.typeOnly);
				}
			}

			if (hitMap.size > 0) {
				actualKit[subpath] = {
					specifiers: [...hitMap.keys()].sort(),
					typeOnly: [...hitMap.values()].every(Boolean),
				};
			}
		}

		// Per-template subpaths carve single components out of the templates barrel, so they may
		// only use SvelteKit modules the barrel already declares.
		const barrelSpecifiers = new Set(EXPECTED_SVELTEKIT_SUBPATHS["./templates"].specifiers);
		for (const subpath of Object.keys(actualKit)) {
			if (!subpath.startsWith("./templates/")) continue;
			expect(actualKit[subpath].specifiers.every((s) => barrelSpecifiers.has(s))).toBe(true);
			delete actualKit[subpath];
		}

		expect(unresolvedAll).toEqual([]);
		expect(actualKit["./runtime/forms"]).toBeUndefined();
		expect(actualKit).toEqual(EXPECTED_SVELTEKIT_SUBPATHS);
	});

	it("type-checks the autosave fixture with @sveltejs/kit and $app/* absent", () => {
		const fixtureDir = path.join(repoRoot, "ts/tests/fixtures/autosave-without-sveltekit");
		const fixtureSource = fs.readFileSync(path.join(fixtureDir, "index.ts"), "utf8");
		const tscBin = path.join(repoRoot, "node_modules/typescript/bin/tsc");

		const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), "underlay-no-sveltekit-"));
		try {
			// Copy package sources into the isolated temp root so repoRoot/node_modules/@sveltejs/kit
			// is never reachable by TypeScript's parent-directory module resolution.
			fs.cpSync(path.join(repoRoot, "ts/src"), path.join(tempRoot, "ts/src"), {
				recursive: true,
			});

			// Place only runtime/forms' own non-SvelteKit deps/peers in temp node_modules.
			const tempNodeModules = path.join(tempRoot, "node_modules");
			fs.mkdirSync(tempNodeModules, { recursive: true });
			for (const pkg of ["esm-env", "svelte", "zod"]) {
				fs.symlinkSync(
					path.join(repoRoot, "node_modules", pkg),
					path.join(tempNodeModules, pkg),
					"dir",
				);
			}

			const baseCompilerOptions = {
				target: "ES2022",
				module: "ESNext",
				moduleResolution: "Bundler",
				lib: ["ES2022", "DOM"],
				types: [],
				strict: true,
				noEmit: true,
				skipLibCheck: true,
				paths: {
					"@inflatable-cookie/underlay/runtime/forms": ["./ts/src/runtime/forms.ts"],
					"@inflatable-cookie/underlay/client/navigation": ["./ts/src/client/navigation.ts"],
					"@inflatable-cookie/underlay/client/sveltekit": ["./ts/src/client/sveltekit.ts"],
				},
			};

			fs.writeFileSync(path.join(tempRoot, "index.ts"), fixtureSource);
			fs.writeFileSync(
				path.join(tempRoot, "tsconfig.json"),
				JSON.stringify(
					{
						compilerOptions: baseCompilerOptions,
						include: ["index.ts"],
					},
					null,
					"\t",
				),
			);

			execFileSync(process.execPath, [tscBin, "-p", path.join(tempRoot, "tsconfig.json")], {
				cwd: tempRoot,
				stdio: "pipe",
			});

			// Prove the same isolated environment rejects SvelteKit-dependent subpaths.
			function runTscExpectError(entryFile: string, code: string, configName: string): string {
				fs.writeFileSync(path.join(tempRoot, entryFile), code);
				const configPath = path.join(tempRoot, configName);
				fs.writeFileSync(
					configPath,
					JSON.stringify(
						{
							compilerOptions: baseCompilerOptions,
							include: [entryFile],
						},
						null,
						"\t",
					),
				);
				try {
					execFileSync(process.execPath, [tscBin, "-p", configPath], {
						cwd: tempRoot,
						stdio: "pipe",
					});
					return "";
				} catch (error) {
					const execError = error as { stdout?: Buffer; stderr?: Buffer };
					return `${execError.stdout?.toString() ?? ""}${execError.stderr?.toString() ?? ""}`;
				}
			}

			expect(
				runTscExpectError(
					"needs-app.ts",
					'export { gotoWithContext } from "@inflatable-cookie/underlay/client/navigation";\n',
					"tsconfig-app.json",
				),
			).toMatch(/Cannot find module '\$app\/(navigation|env)'/);

			expect(
				runTscExpectError(
					"needs-kit.ts",
					'export { createAuthHandle } from "@inflatable-cookie/underlay/client/sveltekit";\n',
					"tsconfig-kit.json",
				),
			).toMatch(/Cannot find module '@sveltejs\/kit(\/hooks)?'/);
		} finally {
			fs.rmSync(tempRoot, { recursive: true, force: true });
		}
	}, 30_000);
});
