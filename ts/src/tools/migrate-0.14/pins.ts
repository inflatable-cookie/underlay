import { isTable } from "./map.js";
import { applyEdits, type Edit } from "./rust.js";
import { underlayGit } from "./cargo.js";

export type PackagePins = { ts: string; config: string };

const dependencyFields = new Set([
	"dependencies",
	"devDependencies",
	"peerDependencies",
	"optionalDependencies",
	"overrides",
	"resolutions",
]);

export function rewritePackagePins(source: string, pins: PackagePins) {
	const data: unknown = JSON.parse(source);
	if (!isTable(data)) throw new Error("Expected a package.json object");
	const edits: Edit[] = [];
	const tokens = [...source.matchAll(/"(?:\\[^]|[^"\\])*"|[{}\[\]:,]|[^\s{}\[\]:,]+/g)];
	let index = 0;

	function value(path: string[]) {
		const token = tokens[index++];
		switch (token[0]) {
			case "{":
				while (tokens[index][0] !== "}") {
					const key: unknown = JSON.parse(tokens[index][0]);
					index += 2; // Key and colon
					if (typeof key !== "string") throw new Error("Expected a package.json key");
					value([...path, key]);
					if (tokens[index][0] === ",") index++;
				}
				index++;
				break;
			case "[":
				while (tokens[index][0] !== "]") {
					value([...path, ""]);
					if (tokens[index][0] === ",") index++;
				}
				index++;
				break;
			default: {
				if (path.length !== 2 || !dependencyFields.has(path[0]) || !token[0].startsWith('"'))
					return;
				const kind =
					path[1] === "@inflatable-cookie/underlay"
						? "ts"
						: path[1] === "@inflatable-cookie/underlay-config"
							? "config"
							: undefined;
				if (!kind) return;
				const current: unknown = JSON.parse(token[0]);
				if (typeof current !== "string") return;
				const [url] = current.split("#");
				if (!underlayGit.test(url)) return;
				const replacement = pins[kind].startsWith("file:") ? pins[kind] : `${url}#${pins[kind]}`;
				if (replacement !== current) {
					edits.push({
						start: token.index,
						end: token.index + token[0].length,
						text: JSON.stringify(replacement),
					});
				}
			}
		}
	}
	value([]);
	const patched =
		isTable(data.patchedDependencies) &&
		Object.keys(data.patchedDependencies).some((name) =>
			/^@inflatable-cookie\/underlay(?:-config)?@/.test(name),
		);
	return { text: applyEdits(source, edits), patched: patched && edits.length > 0 };
}
