import { dirname, join, resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { parse } from "smol-toml";
import { isStrings, isTable, moves, type Table } from "./map.js";
import { editToml } from "./toml.js";
import { rewriteRust } from "./rust.js";

export type RustPin = { tag: string } | { rev: string };

interface DependencyTable {
	path: string[];
	entries: Table;
	workspace: boolean;
}

interface RustFile {
	path: string;
	result: ReturnType<typeof rewriteRust>;
}

export interface Manifest {
	path: string;
	source: string;
	data: Table;
	tables: DependencyTable[];
	files: RustFile[];
}

type Features = Map<string, Set<string>>;
type Dep = Table;

const dependencySections = ["dependencies", "dev-dependencies", "build-dependencies"];
export const defaultGit = "ssh://git@github.com/inflatable-cookie/underlay.git";
export const underlayGit =
	/^(?:(?:git\+)?(?:https?|ssh):\/\/(?:git@)?github\.com\/|git@github\.com:|github:)?inflatable-cookie\/underlay(?:\.git)?$/;
const retainedCrates = new Set([
	"underlay-ai-runtime",
	"underlay-auth",
	"underlay-config",
	"underlay-core",
	"underlay-db",
	"underlay-devtools",
	"underlay-email",
	"underlay-http",
	"underlay-jobs",
	"underlay-storage",
	"underlay-testing",
	"underlay-validation-derive",
]);

function plain(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(plain);
	if (isTable(value) && Object.getPrototypeOf(value) === null) {
		return Object.fromEntries(Object.entries(value).map(([key, value]) => [key, plain(value)]));
	}
	return value;
}

export function readManifest(path: string, source: string): Manifest {
	const data = plain(parse(source));
	if (!isTable(data)) throw new Error("Expected a Cargo manifest");
	const tables: DependencyTable[] = [];
	function collect(container: Table, prefix: string[], sections: string[]) {
		for (const section of sections) {
			const entries = container[section];
			if (isTable(entries))
				tables.push({ path: [...prefix, section], entries, workspace: prefix[0] === "workspace" });
		}
	}
	collect(data, [], dependencySections);
	if (isTable(data.workspace)) collect(data.workspace, ["workspace"], ["dependencies"]);
	if (isTable(data.target)) {
		for (const [target, entry] of Object.entries(data.target)) {
			if (isTable(entry)) collect(entry, ["target", target], dependencySections);
		}
	}
	return { path, source, data, tables, files: [] };
}

const depTable = (value: unknown): Dep => {
	if (typeof value === "string") return { version: value };
	if (isTable(value)) return value;
	throw new Error("Invalid Cargo dependency");
};

const featuresOf = (dep: Dep): string[] => (isStrings(dep.features) ? dep.features : []);
const addFeatures = (destinations: Features, crate: string, features: string[]) => {
	const existing = destinations.get(crate) ?? new Set<string>();
	for (const feature of features) existing.add(feature);
	destinations.set(crate, existing);
};

function pinDependency(dep: Dep, pin: RustPin): Dep {
	const { tag, rev, branch, ...rest } = dep;
	return { ...rest, ...pin };
}

function movedSource(dep: Dep, target: string, pin: RustPin): Dep {
	const { features, package: _package, version, ...source } = dep;
	if (typeof dep.git === "string" && !underlayGit.test(dep.git)) {
		throw new Error(`Review the custom Rust dependency source for ${target}`);
	}
	if (typeof dep.path === "string") {
		return { ...source, path: join(dirname(dep.path), target) };
	}
	return pinDependency({ ...source, git: dep.git ?? defaultGit }, pin);
}

function mergeDependency(current: Dep | undefined, incoming: Dep, name: string): Dep {
	if (!current) return incoming;
	const separate = (dep: Dep) => {
		const { features, optional, "default-features": defaults, ...source } = dep;
		return source;
	};
	if (!isDeepStrictEqual(separate(current), separate(incoming))) {
		throw new Error(`Conflicting sources or dependency options for ${name}`);
	}
	if ((current.optional === true) !== (incoming.optional === true) || current.optional === true) {
		throw new Error(`Merging optional dependency ${name} would change its activation`);
	}
	const merged = { ...current };
	const features = [...new Set([...featuresOf(current), ...featuresOf(incoming)])];
	if (features.length) merged.features = features;
	if (incoming["default-features"] !== false) delete merged["default-features"];
	return merged;
}

export function rewriteCargo(manifests: Map<string, Manifest>, pin: RustPin) {
	const workspaceAdds = new Map<DependencyTable, Map<string, Dep>>();
	const results = new Map<string, { text: string; crates: Features }>();
	const errors: string[] = [];
	const replacements = new Map<Manifest, { table: DependencyTable; entries: Table }[]>();

	function workspaceFor(manifest: Manifest) {
		const { data, path } = manifest;
		const explicit = isTable(data.package) ? data.package.workspace : undefined;
		if (typeof explicit === "string")
			return manifests.get(resolve(dirname(path), explicit, "Cargo.toml"));
		let directory = dirname(path);
		while (true) {
			const candidate = manifests.get(join(directory, "Cargo.toml"));
			if (candidate && isTable(candidate.data.workspace)) return candidate;
			const parent = dirname(directory);
			if (parent === directory) return;
			directory = parent;
		}
	}

	function plan(manifest: Manifest) {
		const inheritedTable = workspaceFor(manifest)?.tables.find((table) => table.workspace);
		const crateFeatures = new Map<DependencyTable, Map<string, Features>>();
		const build = isTable(manifest.data.package) ? manifest.data.package.build : undefined;
		const buildPath = resolve(
			dirname(manifest.path),
			typeof build === "string" ? build : "build.rs",
		);
		for (const { path, result } of manifest.files) {
			const testTarget = /^(tests|examples|benches)\//.test(
				path.slice(dirname(manifest.path).length + 1),
			);
			for (const { from, to, features, testOnly } of result.requirements) {
				const section =
					path === buildPath
						? "build-dependencies"
						: testTarget || testOnly
							? "dev-dependencies"
							: "dependencies";
				const declared = manifest.tables.filter(
					(table) => !table.workspace && Object.hasOwn(table.entries, from),
				);
				const matching = declared.filter((table) => table.path.at(-1) === section);
				// A test can use a regular dependency, and a module loaded
				// only by tests may live in a separate file under src/.
				const fallback =
					section === "build-dependencies"
						? undefined
						: section === "dev-dependencies"
							? "dependencies"
							: "dev-dependencies";
				const tables = matching.length
					? matching
					: declared.filter((table) => table.path.at(-1) === fallback);
				if (!tables.length) {
					errors.push(`${path}: No dependency declaration found for ${from}`);
					continue;
				}
				for (const table of tables) {
					const dependencies = crateFeatures.get(table) ?? new Map<string, Features>();
					const destinations = dependencies.get(from) ?? new Map<string, Set<string>>();
					addFeatures(destinations, to, features);
					dependencies.set(from, destinations);
					crateFeatures.set(table, dependencies);
				}
			}
		}

		const planned: { table: DependencyTable; entries: Table }[] = [];
		for (const table of manifest.tables.filter((table) => !table.workspace)) {
			const entries: Table = { ...table.entries };
			const staged = new Map<string, Dep>();
			for (const [name, value] of Object.entries(table.entries)) {
				const dep = depTable(value);
				const inherited =
					dep.workspace === true && inheritedTable && Object.hasOwn(inheritedTable.entries, name)
						? depTable(inheritedTable.entries[name])
						: undefined;
				const source = inherited ?? dep;
				const actual = source.package ?? name;
				if (typeof actual !== "string") throw new Error(`Invalid package name for ${name}`);
				const old = moves.get(actual);
				const requirements = crateFeatures.get(table)?.get(name) ?? new Map<string, Set<string>>();
				if (!old) {
					entries[name] = retainedDependency(name, dep, value, requirements);
					continue;
				}
				if (actual !== name)
					throw new Error(
						`Migrating renamed dependency ${name} (package = ${actual}) needs review`,
					);
				if (dep.workspace && !inherited) throw new Error(`Missing workspace dependency ${name}`);
				if (dep.optional === true) {
					throw new Error(`Review activation of optional dependency ${name} before migrating it`);
				}
				delete entries[name];

				for (const rule of old) {
					if (!rule.items)
						addFeatures(requirements, rule.to_crate, rule.feature ? [rule.feature] : []);
					if (
						(dep["default-features"] ?? source["default-features"]) !== false &&
						rule.default_features
					) {
						addFeatures(requirements, rule.to_crate, rule.default_features);
					}
				}
				for (const feature of new Set([...featuresOf(source), ...featuresOf(dep)])) {
					const rules = old.filter((rule) => Object.hasOwn(rule.features ?? {}, feature));
					if (!rules.length) throw new Error(`Unmapped Cargo feature ${name}/${feature}`);
					for (const rule of rules) {
						const mapped = rule.features?.[feature];
						addFeatures(requirements, rule.to_crate, [
							...(rule.feature ? [rule.feature] : []),
							...(mapped ? [mapped] : []),
						]);
					}
				}
				for (const [target, features] of requirements) {
					let next: Dep;
					if (inheritedTable && inherited) {
						const root = workspaceAdds.get(inheritedTable) ?? new Map<string, Dep>();
						root.set(
							target,
							mergeDependency(root.get(target), movedSource(inherited, target, pin), target),
						);
						workspaceAdds.set(inheritedTable, root);
						next = { workspace: true };
						if (dep["default-features"] === false) next["default-features"] = false;
					} else {
						next = movedSource(dep, target, pin);
					}
					if (features.size) next.features = [...features];
					staged.set(target, mergeDependency(staged.get(target), next, target));
				}
			}
			for (const [name, dep] of staged) {
				const current = Object.hasOwn(entries, name) ? depTable(entries[name]) : undefined;
				entries[name] = mergeDependency(current, dep, name);
			}
			planned.push({ table, entries });
		}
		replacements.set(manifest, planned);
	}

	function retainedDependency(name: string, dep: Dep, original: unknown, requirements: Features) {
		const actual = dep.package ?? name;
		const official = typeof dep.git === "string" && underlayGit.test(dep.git);
		if (official && typeof actual === "string" && !retainedCrates.has(actual)) {
			throw new Error(`Unmapped Underlay crate ${actual}`);
		}
		const needed = requirements.get(name);
		if (!official && !needed?.size) return original;
		const next = official ? pinDependency(dep, pin) : { ...dep };
		if (needed?.size) next.features = [...new Set([...featuresOf(next), ...needed])];
		return next;
	}

	for (const manifest of manifests.values()) {
		try {
			plan(manifest);
		} catch (error) {
			errors.push(`${manifest.path}: ${error instanceof Error ? error.message : error}`);
		}
	}
	if (errors.length) return { results, errors };

	for (const [manifest, planned] of replacements) {
		try {
			for (const table of manifest.tables.filter((table) => table.workspace)) {
				const entries: Table = {};
				for (const [name, value] of Object.entries(table.entries)) {
					const dep = depTable(value);
					const actual = dep.package ?? name;
					if (typeof actual === "string" && moves.has(actual)) {
						if (actual !== name)
							throw new Error(`Migrating renamed workspace dependency ${name} needs review`);
						for (const feature of featuresOf(dep)) {
							if (!moves.get(actual)?.some((rule) => Object.hasOwn(rule.features ?? {}, feature))) {
								throw new Error(`Unmapped Cargo feature ${name}/${feature}`);
							}
						}
					} else {
						entries[name] = retainedDependency(name, dep, value, new Map());
					}
				}
				for (const [name, dep] of workspaceAdds.get(table) ?? []) {
					const current = Object.hasOwn(entries, name) ? depTable(entries[name]) : undefined;
					entries[name] = mergeDependency(current, dep, name);
				}
				planned.push({ table, entries });
			}
			const edits: { key: string[]; values: Table }[] = [];
			const crates: Features = new Map();
			for (const { table, entries } of planned) {
				const nextNames = Object.keys(entries).filter(
					(name) => !Object.hasOwn(table.entries, name),
				);
				const anchor = Object.keys(table.entries).find((name) => !Object.hasOwn(entries, name));
				for (const [name, before] of Object.entries(table.entries)) {
					const values: Table = {};
					if (Object.hasOwn(entries, name)) values[name] = entries[name];
					if (name === anchor) for (const next of nextNames) values[next] = entries[next];
					if (isDeepStrictEqual(values, { [name]: before })) continue;
					edits.push({ key: [...table.path, name], values });
					for (const [crate, value] of Object.entries(values))
						addFeatures(crates, crate, featuresOf(depTable(value)));
				}
			}
			const { patch, replace } = manifest.data;
			const patchedTables = isTable(patch) ? Object.values(patch).filter(isTable) : [];
			if (isTable(replace)) patchedTables.push(replace);
			for (const patched of patchedTables) {
				for (const [specifier, value] of Object.entries(patched)) {
					const name = specifier.split(":")[0];
					const dep = depTable(value);
					const crate = typeof dep.package === "string" ? dep.package : name;
					if (moves.has(crate) || retainedCrates.has(crate)) {
						throw new Error(`Review the Cargo source override for ${specifier}`);
					}
				}
			}
			if (isTable(manifest.data.features)) {
				for (const [name, feature] of Object.entries(manifest.data.features)) {
					if (!isStrings(feature)) continue;
					const refs = feature.filter((value) =>
						moves.has(value.replace(/^dep:/, "").split(/[?/]/)[0]),
					);
					if (refs.length)
						throw new Error(`Review Cargo feature ${name} forwarding ${refs.join(", ")}`);
				}
			}
			const text = editToml(manifest.source, edits);
			const parsed = readManifest(manifest.path, text);
			for (const { table, entries } of planned) {
				const actual = parsed.tables.find((candidate) =>
					isDeepStrictEqual(candidate.path, table.path),
				);
				if (!isDeepStrictEqual(actual?.entries ?? {}, entries)) {
					throw new Error(`Could not preserve the semantics of [${table.path.join(".")}]`);
				}
			}
			results.set(manifest.path, { text, crates });
		} catch (error) {
			errors.push(`${manifest.path}: ${error instanceof Error ? error.message : error}`);
		}
	}
	return { results, errors };
}
