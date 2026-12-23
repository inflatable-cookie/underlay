import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
// ts/scripts -> repo root
const repoRoot = path.resolve(scriptDir, "..", "..");

const nightfireDir = "ts/src/nightfire";
const scanRoots = ["ts/src", "ts/config", "ts/bin"];
const extensions = new Set([
	".ts",
	".tsx",
	".mts",
	".cts",
	".js",
	".jsx",
	".mjs",
	".cjs",
	".svelte",
]);

function isNightfireSpecifier(specifier: string): boolean {
	return (
		specifier === "@inflatable-cookie/nightfire" ||
		specifier.startsWith("@inflatable-cookie/nightfire/") ||
		specifier.startsWith("@inflatable-cookie/underlay/nightfire/")
	);
}

function resolvesIntoNightfire(file: string, specifier: string): boolean {
	if (!specifier.startsWith(".")) return false;
	const target = path.posix.normalize(path.posix.join(path.posix.dirname(file), specifier));
	return target === nightfireDir || target.startsWith(`${nightfireDir}/`);
}

function collectFiles(dir: string): string[] {
	const entries = fs.readdirSync(path.join(repoRoot, dir), { withFileTypes: true });
	const files: string[] = [];
	for (const entry of entries) {
		const relative = path.posix.join(dir.replaceAll(path.sep, "/"), entry.name);
		if (entry.isDirectory()) files.push(...collectFiles(relative));
		else if (extensions.has(path.extname(entry.name))) files.push(relative);
	}
	return files;
}

// Covers ESM import/export-from, dynamic import(), CommonJS require(), and
// TypeScript import-equals (import x = require(...)), which reaches the same
// specifier through its require call.
const importPattern = /\b(?:from|import|require(?:\.resolve)?)\s*\(?\s*["'`]([^"'`]+)["'`]/g;

export function findNightfireImports(file: string, source: string): string[] {
	if (file.startsWith(`${nightfireDir}/`)) return [];
	const errors: string[] = [];
	for (const match of source.matchAll(importPattern)) {
		const specifier = match[1];
		if (!isNightfireSpecifier(specifier) && !resolvesIntoNightfire(file, specifier)) continue;
		const line = source.slice(0, match.index).split("\n").length;
		errors.push(
			`${file}:${line} imports Nightfire (${specifier}) outside ${nightfireDir}/. ` +
				"Move it behind an @inflatable-cookie/underlay/nightfire/* entry point.",
		);
	}
	return errors;
}

function main(): void {
	const errors: string[] = [];
	for (const root of scanRoots) {
		for (const file of collectFiles(root)) {
			const source = fs.readFileSync(path.join(repoRoot, file), "utf8");
			errors.push(...findNightfireImports(file, source));
		}
	}

	if (errors.length > 0) {
		console.error(errors.join("\n"));
		process.exit(1);
	}

	console.log("Nightfire imports are confined to ts/src/nightfire/.");
}

const invokedDirectly =
	process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (invokedDirectly) main();
