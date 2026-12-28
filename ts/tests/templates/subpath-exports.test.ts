import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { describe, expect, it } from "vitest";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const templatesDir = path.join(repoRoot, "ts/src/templates");
const barrelPath = path.join(templatesDir, "index.ts");

const manifest = JSON.parse(fs.readFileSync(path.join(repoRoot, "package.json"), "utf8")) as {
	exports: Record<string, string | Record<string, string>>;
};

const SUBPATH_PREFIX = "./templates/";

/** Components the barrel re-exports as `default as Name` from `./Name.svelte`. */
function barrelComponents(): string[] {
	const source = fs.readFileSync(barrelPath, "utf8");
	return [...source.matchAll(/default as (\w+)\s*\}\s*from\s*"\.\/(\w+)\.svelte"/g)].map(
		(match) => {
			expect(match[2], `barrel alias for ${match[1]}`).toBe(match[1]);
			return match[1];
		},
	);
}

/** Static import and re-export specifiers of a source or Svelte file. */
function staticSpecifiers(file: string): string[] {
	const code = fs.readFileSync(file, "utf8");
	const blocks = file.endsWith(".svelte")
		? [...code.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script>/gi)].map((match) => match[1])
		: [code];
	const specifiers: string[] = [];
	for (const block of blocks) {
		const source = ts.createSourceFile(file, block, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
		const visit = (node: ts.Node): void => {
			if (
				(ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) &&
				node.moduleSpecifier &&
				ts.isStringLiteral(node.moduleSpecifier)
			) {
				specifiers.push(node.moduleSpecifier.text);
			}
			ts.forEachChild(node, visit);
		};
		visit(source);
	}
	return specifiers;
}

function resolveRelative(from: string, specifier: string): string {
	const base = path.resolve(path.dirname(from), specifier.replace(/\.js$/, ""));
	for (const candidate of [
		base,
		`${base}.svelte`,
		`${base}.ts`,
		`${base}.svelte.ts`,
		`${base}/index.ts`,
	]) {
		if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) return candidate;
	}
	throw new Error(`${path.relative(repoRoot, from)} imports unresolved ${specifier}`);
}

/**
 * Every template-directory file statically reachable from `entry`, relative to the templates
 * directory. A relative import that leaves the directory ends the walk there, and a self-import
 * of the package's templates barrel is recorded as `index.ts` so it fails the same checks.
 */
function localClosure(entry: string): Set<string> {
	const seen = new Set<string>();
	const reached = new Set<string>();
	const queue = [entry];
	while (queue.length > 0) {
		const file = queue.pop()!;
		if (seen.has(file)) continue;
		seen.add(file);
		reached.add(path.relative(templatesDir, file));
		for (const specifier of staticSpecifiers(file)) {
			if (specifier === "@inflatable-cookie/underlay/templates") reached.add("index.ts");
			if (!specifier.startsWith(".")) continue;
			const target = resolveRelative(file, specifier);
			if (target.startsWith(`${templatesDir}${path.sep}`)) queue.push(target);
		}
	}
	return reached;
}

describe("per-template subpath exports", () => {
	const components = barrelComponents();

	it("keeps the templates barrel export unchanged", () => {
		expect(manifest.exports["./templates"]).toEqual({
			svelte: "./ts/src/templates/index.ts",
			types: "./ts/src/templates/index.ts",
			default: "./ts/src/templates/index.ts",
		});
	});

	it("exports every barrel component as its own subpath, and nothing else", () => {
		const subpaths = Object.keys(manifest.exports)
			.filter((key) => key.startsWith(SUBPATH_PREFIX))
			.map((key) => key.slice(SUBPATH_PREFIX.length));
		expect(components.length).toBeGreaterThan(0);
		expect(subpaths.sort()).toEqual([...components].sort());
	});

	it("resolves each subpath to its own component file", () => {
		for (const name of components) {
			const expected = `./ts/src/templates/${name}.svelte`;
			expect(manifest.exports[`${SUBPATH_PREFIX}${name}`]).toEqual({
				svelte: expected,
				types: expected,
				default: expected,
			});
			expect(fs.existsSync(path.join(repoRoot, expected)), expected).toBe(true);
		}
	});

	it("never reaches the barrel from a component", () => {
		for (const name of components) {
			const closure = localClosure(path.join(templatesDir, `${name}.svelte`));
			expect(closure.has("index.ts"), `${name} reaches the templates barrel`).toBe(false);
		}
	});

	it("keeps AdminDashboardPage free of unrelated heavy templates", () => {
		const closure = localClosure(path.join(templatesDir, "AdminDashboardPage.svelte"));
		for (const heavy of [
			"EntityList",
			"ErrorLogListPage",
			"SystemScheduledTaskDetailPage",
			"UserForm",
		]) {
			expect(closure.has(`${heavy}.svelte`), `AdminDashboardPage reaches ${heavy}`).toBe(false);
		}
		const reachedComponents = components.filter((name) => closure.has(`${name}.svelte`));
		expect(reachedComponents).toEqual(["AdminDashboardPage"]);
	});
});
