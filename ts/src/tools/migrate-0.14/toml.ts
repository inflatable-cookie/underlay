import { parse } from "smol-toml";
import { isTable, type Table } from "./map.js";
import { applyEdits, type Edit } from "./rust.js";

interface Statement extends Edit {
	section: string[];
	key: string[];
	header: boolean;
	tokens: { text: string; start: number; end: number }[];
}

function keyPath(key: string) {
	let node: unknown = parse(`${key} = true`);
	const path: string[] = [];
	while (isTable(node)) {
		const [[part, value]] = Object.entries(node);
		path.push(part);
		node = value;
	}
	return path;
}

const tomlKey = (name: string) => (/^[\w-]+$/.test(name) ? name : JSON.stringify(name));
const dotted = (path: string[]) => path.map(tomlKey).join(".");
const hasPrefix = (path: string[], prefix: string[]) =>
	prefix.every((part, index) => path[index] === part);

function statements(source: string) {
	const result: Statement[] = [];
	let section: string[] = [];
	let tokens: Statement["tokens"] = [];
	let depth = 0;
	// Whole strings keep embedded brackets, comments and newlines opaque.
	const lex =
		/"""(?:\\[\s\S]|[^\\])*?"""+|'''[\s\S]*?'''+|"(?:\\[^]|[^"\\])*"|'[^'\n]*'|#[^\r\n]*|\r?\n|[^\S\r\n]+|[^]/g;
	for (const match of source.matchAll(lex)) {
		const [text] = match;
		if (text === "\n" || text === "\r\n") {
			if (depth === 0) flush();
			continue;
		}
		if (/^[\s#]/.test(text)) continue;
		if (text === "[" || text === "{") depth++;
		if (text === "]" || text === "}") depth--;
		tokens.push({ text, start: match.index, end: match.index + text.length });
	}
	flush();
	return result;

	function flush() {
		if (!tokens.length) return;
		const first = tokens[0];
		const last = tokens[tokens.length - 1];
		const header = first.text === "[";
		let key: string[];
		if (header) {
			const array = tokens[1]?.text === "[";
			const afterOpen = tokens[array ? 1 : 0].end;
			const beforeClose = tokens[tokens.length - (array ? 2 : 1)].start;
			section = keyPath(source.slice(afterOpen, beforeClose));
			key = section;
		} else {
			const equals = tokens.find((token) => token.text === "=");
			if (!equals) throw new Error("Cannot locate TOML assignment");
			key = [...section, ...keyPath(source.slice(first.start, equals.start))];
		}
		result.push({ start: first.start, end: last.end, text: "", section, key, header, tokens });
		tokens = [];
	}
}

function inline(value: unknown): string {
	if (Array.isArray(value)) return `[${value.map(inline).join(", ")}]`;
	if (isTable(value)) {
		return `{ ${Object.entries(value)
			.map(([key, value]) => `${tomlKey(key)} = ${inline(value)}`)
			.join(", ")} }`;
	}
	if (typeof value === "string" || typeof value === "boolean" || typeof value === "number") {
		return JSON.stringify(value);
	}
	throw new Error("Unsupported value in a Cargo dependency");
}

export function editToml(source: string, replacements: { key: string[]; values: Table }[]) {
	if (!replacements.length) return source;
	const locations = statements(source);
	const newline = source.includes("\r\n") ? "\r\n" : "\n";
	const edits: Edit[] = [];
	for (const { key, values } of replacements) {
		const entries = locations.filter((location) => hasPrefix(location.key, key));
		const first = entries[0];
		if (
			!first ||
			entries.some(({ section }) => !hasPrefix(key, section) && section.length !== key.length)
		) {
			throw new Error(`Cannot edit Cargo entry ${dotted(key)} in place`);
		}
		const lines = Object.entries(values).flatMap(([name, value]) => {
			const target = [...key.slice(0, -1), name];
			if (first.header) {
				if (!isTable(value)) throw new Error(`Expected a dependency table for ${name}`);
				return [
					`[${dotted(target)}]`,
					...Object.entries(value).map(([k, v]) => `${tomlKey(k)} = ${inline(v)}`),
				];
			}
			return [`${dotted(target.slice(first.section.length))} = ${inline(value)}`];
		});
		for (const entry of entries) {
			const lineStart = source.lastIndexOf("\n", entry.start - 1) + 1;
			const nextLine = source.indexOf("\n", entry.end);
			const lineEnd = nextLine < 0 ? source.length : nextLine + 1;
			const indent = source.slice(lineStart, entry.start);
			const comments: string[] = [];
			for (let i = 1; i < entry.tokens.length; i++) {
				const gap = source.slice(entry.tokens[i - 1].end, entry.tokens[i].start);
				for (const comment of gap.matchAll(/#[^\r\n]*/g)) comments.push(comment[0]);
			}
			const trailing = source.slice(entry.end, lineEnd).trim();
			const output = entry === first ? [...comments, ...lines] : comments;
			if (trailing) {
				if (output.length) output[output.length - 1] += ` ${trailing}`;
				else output.push(trailing);
			}
			edits.push({
				start: lineStart,
				end: lineEnd,
				text: output.length
					? output.map((line) => indent + line).join(newline) + (nextLine < 0 ? "" : newline)
					: "",
			});
		}
	}
	return applyEdits(source, edits);
}
