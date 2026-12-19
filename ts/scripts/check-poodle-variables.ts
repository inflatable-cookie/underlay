import { readFileSync, readdirSync } from "node:fs";
import path from "node:path";

const root = process.cwd();
const styles = path.join(root, "node_modules/@inflatable-cookie/poodle-core/dist");
const defined = new Set<string>();
function collect(dir: string): void {
	for (const entry of readdirSync(dir, { withFileTypes: true })) {
		const file = path.join(dir, entry.name);
		if (entry.isDirectory()) collect(file);
		else if (file.endsWith(".css")) {
			for (const match of readFileSync(file, "utf8").matchAll(/(--poodle-[\w-]+)\s*:/g))
				defined.add(match[1]);
		}
	}
}
collect(styles);
if (!defined.size) throw new Error("No Poodle CSS variables found in installed package");
function sourceFiles(dir: string): string[] {
	return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
		if (["node_modules", ".git", "dist", "target", ".svelte-kit"].includes(entry.name)) return [];
		const file = path.join(dir, entry.name);
		if (entry.isDirectory()) return sourceFiles(file);
		return entry.isFile() ? [path.relative(root, file)] : [];
	});
}
const files = sourceFiles(root);
let failed = false;
for (const file of files) {
	if (
		!/\.(svelte|css|scss|html|md|ts|js)$/.test(file) ||
		file === "ts/scripts/check-poodle-variables.ts"
	)
		continue;
	const source = readFileSync(path.join(root, file), "utf8");
	for (const match of source.matchAll(/var\(\s*(--poodle-[\w-]+)/g)) {
		if (!defined.has(match[1])) {
			console.error(
				`${file}:${source.slice(0, match.index).split("\n").length}: undefined ${match[1]}`,
			);
			failed = true;
		}
	}
}
if (failed) process.exitCode = 1;
else
	console.log(
		`Poodle CSS variables: all references defined (${defined.size} installed definitions).`,
	);
