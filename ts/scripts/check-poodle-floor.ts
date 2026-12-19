// The workspace installs the newest supported Poodle. This runs the type checks
// and component tests against the lowest version the peer range still claims,
// in a temporary copy so the checkout's install and lockfile are left alone.
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const packageName = "@inflatable-cookie/poodle-svelte";

function run(command: string, args: string[], cwd: string): void {
	console.log(`$ ${command} ${args.join(" ")}`);
	const result = spawnSync(command, args, { cwd, stdio: "inherit" });
	if (result.status !== 0) {
		throw new Error(`${command} ${args.join(" ")} failed`);
	}
}

function readJson(file: string) {
	return JSON.parse(fs.readFileSync(file, "utf8"));
}

function checkFloor(copyRoot: string): void {
	const listed = spawnSync(
		"git",
		["ls-files", "-z", "--cached", "--others", "--exclude-standard"],
		{
			cwd: repoRoot,
			encoding: "utf8",
			maxBuffer: 64 * 1024 * 1024,
		},
	);
	if (listed.status !== 0) {
		throw new Error(`git ls-files failed: ${listed.stderr}`);
	}
	for (const file of listed.stdout.split("\0")) {
		const source = path.join(repoRoot, file);
		if (!file || !fs.existsSync(source)) continue;
		const target = path.join(copyRoot, file);
		fs.mkdirSync(path.dirname(target), { recursive: true });
		fs.cpSync(source, target, { recursive: true, verbatimSymlinks: true });
	}

	const manifestPath = path.join(copyRoot, "package.json");
	const manifest = readJson(manifestPath);
	const range: string = manifest.peerDependencies[packageName];
	const floor = /^>=(\d+\.\d+\.\d+) /.exec(range)?.[1];
	if (!floor) {
		throw new Error(`Cannot read a floor from the ${packageName} range "${range}"`);
	}

	manifest.devDependencies[packageName] = floor;
	// poodle-core releases in step with the adapter and would otherwise float up.
	manifest.overrides = { ...manifest.overrides, "@inflatable-cookie/poodle-core": floor };
	fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, "\t")}\n`);

	run("bun", ["install"], copyRoot);
	for (const name of [packageName, "@inflatable-cookie/poodle-core"]) {
		const installed = readJson(path.join(copyRoot, "node_modules", name, "package.json")).version;
		if (installed !== floor) {
			throw new Error(`Expected ${name} ${floor}, installed ${installed}`);
		}
	}

	console.log(`Checking against Poodle ${floor}`);
	run("bun", ["ts/scripts/check-poodle-variables.ts"], copyRoot);
	run("bun", ["x", "svelte-check", "--tsconfig", "./ts/tsconfig.json"], copyRoot);
	run("bun", ["x", "tsc", "-p", "./ts/tsconfig.json"], copyRoot);
	run("bun", ["x", "vitest", "run", "-c", "vitest.component.config.ts"], copyRoot);
	console.log(`Poodle ${floor} floor check passed.`);
}

function readFloor(manifest: ReturnType<typeof readJson>): string {
	const range: string = manifest.peerDependencies[packageName];
	const floor = /^>=(\d+\.\d+\.\d+) /.exec(range)?.[1];
	if (!floor) {
		throw new Error(`Cannot read a floor from the ${packageName} range "${range}"`);
	}
	return floor;
}

function main(): void {
	const rootManifest = readJson(path.join(repoRoot, "package.json"));
	const developmentVersion: string | undefined = rootManifest.devDependencies?.[packageName];
	const floor = readFloor(rootManifest);

	if (developmentVersion === floor) {
		console.log(
			`Poodle floor ${floor} matches the development version; skipping the duplicate floor check.`,
		);
		return;
	}

	const copyRoot = fs.mkdtempSync(path.join(os.tmpdir(), "underlay-poodle-floor-"));
	try {
		checkFloor(copyRoot);
	} finally {
		fs.rmSync(copyRoot, { recursive: true, force: true });
	}
}

try {
	main();
} catch (error) {
	console.error(error instanceof Error ? error.message : error);
	process.exitCode = 1;
}
