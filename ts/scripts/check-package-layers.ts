import { readFileSync } from "node:fs";
import { posix as path } from "node:path";
import ts from "typescript";

// Classify source files rather than public paths. Some framework-free
// implementations live under patterns and are re-exported by core modules.
const coreDirectories = [
	"ts/bin/",
	"ts/config/",
	"ts/src/client/",
	"ts/src/server/",
	"ts/src/testing/",
	"ts/src/tools/",
	"ts/src/utils/",
	"ts/src/patterns/i18n/",
];
const corePatternFiles = new Set([
	"ts/src/patterns/i18n",
	"ts/src/patterns/media-types/dto",
	"ts/src/patterns/media-types/enums",
	"ts/src/patterns/media-types/labels",
	"ts/src/patterns/media-types/requests",
	"ts/src/patterns/pagination-types",
	"ts/src/patterns/slugify",
]);
const svelteClientFiles = new Set([
	"ts/src/client/index",
	"ts/src/client/navigation",
	"ts/src/client/sveltekit",
	"ts/src/client/useAuth",
]);
const svelteDirectories = ["nightfire", "patterns", "runtime", "styles", "templates"];

function layer(file: string): "core" | "Svelte" | undefined {
	const module = file.replace(/\.(?:[cm]?[jt]sx?)$/, "");
	if (
		/\.(?:svelte|css)$/.test(module) ||
		svelteClientFiles.has(module) ||
		["ts/src/icons.generated", "ts/src/svelte.d"].includes(module)
	) {
		return "Svelte";
	}
	if (corePatternFiles.has(module) || coreDirectories.some((dir) => file.startsWith(dir))) {
		return "core";
	}
	if (svelteDirectories.some((dir) => file.startsWith(`ts/src/${dir}/`))) {
		return "Svelte";
	}
}

type Manifest = {
	name: string;
	peerDependencies: Record<string, string>;
	exports: Record<string, string | Record<string, string>>;
};

function imports(source: ts.SourceFile): ts.StringLiteralLike[] {
	const specifiers: ts.StringLiteralLike[] = [];
	function visit(node: ts.Node): void {
		let specifier: ts.Node | undefined;
		if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) {
			specifier = node.moduleSpecifier;
		} else if (ts.isExternalModuleReference(node)) {
			specifier = node.expression;
		} else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) {
			specifier = node.argument.literal;
		} else if (
			ts.isCallExpression(node) &&
			(node.expression.kind === ts.SyntaxKind.ImportKeyword ||
				(ts.isIdentifier(node.expression) && node.expression.text === "require"))
		) {
			specifier = node.arguments[0];
		}
		if (specifier && ts.isStringLiteralLike(specifier)) specifiers.push(specifier);
		ts.forEachChild(node, visit);
	}
	visit(source);
	return specifiers;
}

function isSvelteImport(file: string, specifier: string, manifest: Manifest): boolean {
	if (specifier.startsWith(".")) {
		const target = path.join(path.dirname(file), specifier);
		// Directory imports can resolve to a barrel with a different layer.
		const resolved = ts.resolveModuleName(
			specifier,
			file,
			{ moduleResolution: ts.ModuleResolutionKind.Bundler },
			ts.sys,
		).resolvedModule;
		return layer(resolved?.resolvedFileName.replace(/^\.\//, "") ?? target) === "Svelte";
	}
	if (specifier.startsWith(`${manifest.name}/`)) {
		const entry = manifest.exports[`.${specifier.slice(manifest.name.length)}`];
		const targets = typeof entry === "string" ? [entry] : Object.values(entry ?? {});
		return targets.some((target) => layer(target.replace(/^\.\//, "")) === "Svelte");
	}
	const packageName = specifier
		.split("/")
		.slice(0, specifier.startsWith("@") ? 2 : 1)
		.join("/");
	return (
		Object.hasOwn(manifest.peerDependencies, packageName) ||
		["$app", "$env", "$service-worker"].includes(packageName)
	);
}

const manifest: Manifest = JSON.parse(readFileSync("package.json", "utf8"));
const files = new Bun.Glob(
	"ts/{src,bin,config}/**/*.{ts,tsx,mts,cts,js,jsx,mjs,cjs,svelte,css}",
).scanSync();
const errors: string[] = [];
for (const file of [...files].sort()) {
	const fileLayer = layer(file);
	if (!fileLayer) errors.push(`${file} has no package layer.`);
	if (fileLayer !== "core") continue;
	const source = ts.createSourceFile(
		file,
		readFileSync(file, "utf8"),
		ts.ScriptTarget.Latest,
		true,
	);
	for (const specifier of imports(source)) {
		if (!isSvelteImport(file, specifier.text, manifest)) continue;
		const { line } = source.getLineAndCharacterOfPosition(specifier.getStart(source));
		errors.push(`${file}:${line + 1} core source imports Svelte-layer module ${specifier.text}.`);
	}
}

if (errors.length) {
	console.error(errors.join("\n"));
	process.exitCode = 1;
} else {
	console.log("TypeScript package layers look valid.");
}
