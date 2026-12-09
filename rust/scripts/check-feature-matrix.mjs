import { dirname, join } from "node:path";

const [mode, ...requested] = process.argv.slice(2);
if (mode !== "check" && mode !== "weight") {
	throw new Error("Usage: check-feature-matrix.mjs <check|weight> [crate ...]");
}

// Local library checks run inside oxide exec. GitHub-hosted CI uses its
// runner's Cargo toolchain for both gates.
const hosted =
	process.env.GITHUB_ACTIONS === "true" && process.env.RUNNER_ENVIRONMENT === "github-hosted";
const cargo = mode === "check" || hosted ? ["cargo"] : ["oxide"];
const metadata = JSON.parse(
	capture([...cargo, "metadata", "--locked", "--no-deps", "--format-version", "1"]),
);
const members = new Set(metadata.workspace_members);
const packages = metadata.packages.filter((pkg) => members.has(pkg.id));
const workspaceNames = new Set(packages.map((pkg) => pkg.name));
for (const name of requested) {
	if (!workspaceNames.has(name)) throw new Error(`Unknown workspace crate: ${name}`);
}

let failed = false;
for (const pkg of packages.sort((a, b) => a.name.localeCompare(b.name))) {
	if (requested.length && !requested.includes(pkg.name)) continue;

	const features = ["no-default-features", ...Object.keys(pkg.features).sort()];
	const budget = mode === "weight" ? await readBudget(pkg, features) : null;
	for (const feature of features) {
		const args = ["--locked", "-p", pkg.name, "--no-default-features"];
		if (feature !== "no-default-features") args.push("-F", feature);

		if (!budget) {
			console.log(`Checking ${pkg.name} (${feature})`);
			// A single package and a library-only check keep peer features and
			// dev-dependencies out of the build under workspace resolver 2.
			const result = Bun.spawnSync([...cargo, "check", "--lib", ...args], {
				stdout: "inherit",
				stderr: "inherit",
			});
			failed ||= result.exitCode !== 0;
			continue;
		}

		const tree = capture([
			...cargo,
			"tree",
			...args,
			"-e",
			"normal",
			"--target",
			"all",
			"--prefix",
			"depth",
			"--format",
			"{p}",
			"--color",
			"never",
		]);
		const roots = new Set();
		const dependencies = new Set();
		const forbidden = new Set();
		for (const line of tree.trimEnd().split("\n")) {
			const entry = /^(\d+)([^\s]+) v\S+/.exec(line);
			if (!entry) throw new Error(`Unexpected cargo tree output: ${line}`);
			const [, depth, name] = entry;
			if (workspaceNames.has(name)) continue;
			if (depth === "1") roots.add(name);
			dependencies.add(line.slice(depth.length).replace(/ \(\*\)$/, ""));
			if (budget.forbiddenPrefixes.some((prefix) => name.startsWith(prefix))) forbidden.add(name);
		}

		const unexpected = [...roots].filter((name) => !budget.features[feature].includes(name));
		console.log(
			`${pkg.name}\t${feature}\t${roots.size} roots\t${dependencies.size} third-party packages`,
		);
		if (unexpected.length) {
			console.error(`  Outside root budget: ${unexpected.join(", ")}`);
			failed = true;
		}
		if (forbidden.size) {
			console.error(`  Forbidden in dependency tree: ${[...forbidden].join(", ")}`);
			failed = true;
		}
	}
}

if (failed) process.exitCode = 1;

function capture(args) {
	const result = Bun.spawnSync(args, { stdout: "pipe", stderr: "inherit" });
	if (result.exitCode !== 0)
		throw new Error(`Command failed (${result.exitCode}): ${args.join(" ")}`);
	return result.stdout.toString();
}

async function readBudget(pkg, features) {
	const path = join(dirname(pkg.manifest_path), "weight.toml");
	const budget = Bun.TOML.parse(await Bun.file(path).text());
	const forbiddenPrefixes = budget.forbidden_prefixes ?? [];
	if (!isStringList(forbiddenPrefixes)) throw new Error(`${path}: invalid forbidden_prefixes`);
	for (const feature of features) {
		if (!isStringList(budget.features?.[feature])) {
			throw new Error(`${path}: missing or invalid budget for ${feature}`);
		}
	}
	for (const feature of Object.keys(budget.features)) {
		if (!features.includes(feature)) throw new Error(`${path}: unknown feature ${feature}`);
	}
	return { features: budget.features, forbiddenPrefixes };
}

function isStringList(value) {
	return (
		Array.isArray(value) && value.every((entry) => typeof entry === "string" && entry.length > 0)
	);
}
