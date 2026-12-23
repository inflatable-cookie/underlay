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

const importPattern = /\b(?:from|import)\s*\(?\s*["']([^"']+)["']/g;
const errors: string[] = [];

for (const root of scanRoots) {
	for (const file of collectFiles(root)) {
		if (file.startsWith(`${nightfireDir}/`)) continue;
		const source = fs.readFileSync(path.join(repoRoot, file), "utf8");
		for (const match of source.matchAll(importPattern)) {
			const specifier = match[1];
			if (!isNightfireSpecifier(specifier) && !resolvesIntoNightfire(file, specifier)) continue;
			const line = source.slice(0, match.index).split("\n").length;
			errors.push(
				`${file}:${line} imports Nightfire (${specifier}) outside ${nightfireDir}/. ` +
					"Move it behind an @inflatable-cookie/underlay/nightfire/* entry point.",
			);
		}
	}
}

if (errors.length > 0) {
	console.error(errors.join("\n"));
	process.exit(1);
}

console.log("Nightfire imports are confined to ts/src/nightfire/.");
