import { cargoName, moves, pathFeatures, resolveMove, rustName } from "./map.js";

export interface Edit {
	start: number;
	end: number;
	text: string;
}

export function applyEdits(source: string, edits: Edit[]) {
	let offset = 0;
	const parts: string[] = [];
	for (const { start, end, text } of edits.sort((a, b) => a.start - b.start)) {
		if (start < offset) throw new Error("Overlapping migration edits");
		parts.push(source.slice(offset, start), text);
		offset = end;
	}
	return parts.join("") + source.slice(offset);
}

interface Token {
	text: string;
	start: number;
	end: number;
}

interface UseLeaf {
	path: Token[];
	absolute: boolean;
	alias?: string;
}

interface Requirement {
	from: string;
	to: string;
	features: string[];
	testOnly: boolean;
}

const identifier = /^(?:r#)?[_\p{ID_Start}][_\p{ID_Continue}]*$/u;

// Rust raw strings have a matching number of hashes. Lifetimes are left as
// tokens, while character literals, strings and comments are opaque.
function lexRust(source: string) {
	const tokens: Token[] = [];
	const comments: Token[] = [];
	const lex =
		/\s+|\/\/[^\r\n]*|\/\*|(?:br|cr|r)(#*)"|(?:b|c)?"(?:\\[\s\S]|[^"\\])*"|b?'(?:\\(?:u\{[\da-fA-F_]+\}|x[\da-fA-F]{2}|[\s\S])|[^'\\\r\n])'|(?:r#)?[_\p{ID_Start}][_\p{ID_Continue}]*|::|[^]/guy;
	for (let match = lex.exec(source); match; match = lex.exec(source)) {
		const value = match[0];
		if (/^\s/.test(value)) continue;
		if (value === "/*") {
			let depth = 1;
			const delimiters = /\/\*|\*\//g;
			delimiters.lastIndex = lex.lastIndex;
			let nested: RegExpExecArray | null;
			while (depth && (nested = delimiters.exec(source))) {
				depth += nested[0] === "/*" ? 1 : -1;
			}
			lex.lastIndex = depth ? source.length : delimiters.lastIndex;
		}
		if (match[1] !== undefined) {
			const close = '"' + match[1];
			const end = source.indexOf(close, lex.lastIndex);
			lex.lastIndex = end < 0 ? source.length : end + close.length;
		}
		const token = {
			text: source.slice(match.index, lex.lastIndex),
			start: match.index,
			end: lex.lastIndex,
		};
		(value.startsWith("//") || value === "/*" ? comments : tokens).push(token);
	}
	return { tokens, comments };
}

function parseUse(tokens: Token[], start: number) {
	const leaves: UseLeaf[] = [];
	let index = start;
	const next = () => tokens[index]?.text;
	function tree(prefix: Token[], absolute: boolean): boolean {
		if (!prefix.length && next() === "::") {
			absolute = true;
			index++;
		}
		if (next() === "{") {
			index++;
			while (next() !== "}") {
				if (!tree(prefix, absolute)) return false;
				if (next() !== ",") break;
				index++;
			}
			if (next() !== "}") return false;
			index++;
			return true;
		}
		const segment = tokens[index];
		if (!segment || !(identifier.test(segment.text) || segment.text === "*")) return false;
		index++;
		const path = [...prefix, segment];
		if (next() === "::") {
			index++;
			return tree(path, absolute);
		}
		let alias: string | undefined;
		if (next() === "as") {
			index++;
			alias = next();
			if (!alias || !identifier.test(alias)) return false;
			index++;
		}
		leaves.push({ path, absolute, alias });
		return true;
	}
	if (tree([], false) && next() === ";") return { leaves, end: index };
}

// A path may be directly preceded by a keyword and an absolute ::.
const pathIntroducers = new Set([
	"as",
	"async",
	"break",
	"const",
	"dyn",
	"else",
	"for",
	"if",
	"impl",
	"in",
	"match",
	"mut",
	"return",
	"static",
	"type",
	"unsafe",
	"where",
	"while",
	"yield",
]);

function testScopes(tokens: Token[]) {
	const scopes: { start: number; end: number }[] = [];
	const cfgTest = ["#", "[", "cfg", "(", "test", ")", "]"];
	for (let i = 0; i < tokens.length; i++) {
		if (!cfgTest.every((text, offset) => tokens[i + offset]?.text === text)) continue;
		const start = tokens[i].start;
		let depth = 0;
		for (let position = i + cfgTest.length; position < tokens.length; position++) {
			const token = tokens[position];
			if (token.text === ";" && depth === 0) {
				scopes.push({ start, end: token.end });
				break;
			}
			if (["(", "[", "{"].includes(token.text)) depth++;
			if ([")", "]", "}"].includes(token.text)) depth--;
			if (token.text === "}" && depth === 0) {
				scopes.push({ start, end: token.end });
				break;
			}
		}
	}
	return scopes;
}

export function rewriteRust(source: string) {
	const { tokens, comments } = lexRust(source);
	const tests = testScopes(tokens);
	const edits: Edit[] = [];
	const requirements: Requirement[] = [];
	const diagnostics: { offset: number; message: string }[] = [];
	const normalize = (token: Token) => token.text.replace(/^r#/, "");
	const warn = (token: Token, message: string) =>
		diagnostics.push({ offset: token.start, message });

	function mapPath(path: Token[]) {
		const [root, ...tail] = path;
		const from = cargoName(normalize(root));
		const parts = tail.map(normalize);
		const old = moves.has(from);
		const move = old ? resolveMove(from, parts[0]) : undefined;
		if (old && !move) {
			warn(root, `Unmapped Rust path ${path.map((token) => token.text).join("::")}`);
			return;
		}
		const to = move?.to_crate ?? from;
		const extra = (pathFeatures.get(from) ?? [])
			.filter(({ prefix }) => prefix.every((part, index) => parts[index] === part))
			.map(({ feature }) => feature);
		const features = [...new Set([...(move?.feature ? [move.feature] : []), ...extra])];
		if (move || features.length) {
			const testOnly = tests.some(({ start, end }) => root.start >= start && root.start < end);
			requirements.push({ from, to, features, testOnly });
		}
		if (move) {
			const module = parts[0] && move.macros?.includes(parts[0]) ? "" : `::${move.module}`;
			return rustName(to) + module;
		}
	}

	for (let i = 0; i < tokens.length; i++) {
		const token = tokens[i];
		if (token.text === "use") {
			const statement = parseUse(tokens, i + 1);
			if (statement) {
				const replacements = new Map<Token, Set<string>>();
				const leaves = statement.leaves.map((leaf) => {
					const [root, ...tail] = leaf.path;
					const isSelf = tail.at(-1)?.text === "self";
					const prefix = mapPath(isSelf ? leaf.path.slice(0, -1) : leaf.path);
					if (prefix) {
						const variants = replacements.get(root) ?? new Set();
						variants.add(prefix);
						replacements.set(root, variants);
					}
					const segments = [prefix ?? root.text, ...tail.map((part) => part.text)];
					let alias = leaf.alias;
					if (isSelf) {
						segments.pop();
						if (prefix && tail.length === 1) alias ??= root.text;
					}
					if (prefix && !tail.length) alias ??= root.text;
					return { leaf, prefix, path: (leaf.absolute ? "::" : "") + segments.join("::"), alias };
				});
				const end = tokens[statement.end].start;
				const rebuild = leaves.some(
					({ leaf, prefix }) =>
						prefix &&
						(leaf.path.length === 1 ||
							(leaf.path.length === 2 && leaf.path[1].text === "self") ||
							(replacements.get(leaf.path[0])?.size ?? 0) > 1),
				);
				if (rebuild) {
					if (comments.some((comment) => comment.start >= token.end && comment.start < end)) {
						warn(token, "Rewrite this grouped import manually to preserve its comments");
					} else {
						const paths = leaves.map(({ path, alias }) => path + (alias ? ` as ${alias}` : ""));
						const tree = paths.length === 1 ? paths[0] : `{${paths.join(", ")}}`;
						edits.push({ start: token.end, end, text: ` ${tree}` });
					}
				} else {
					for (const [root, variants] of replacements) {
						const [text] = variants;
						edits.push({ start: root.start, end: root.end, text });
					}
				}
				i = statement.end;
				continue;
			}
		}

		if (token.text === "extern" && tokens[i + 1]?.text === "crate") {
			const root = tokens[i + 2];
			if (root && moves.has(cargoName(normalize(root)))) {
				const rules = moves.get(cargoName(normalize(root))) ?? [];
				const attribute = source.slice(Math.max(0, token.start - 300), token.start);
				if (
					rules.some((rule) => rule.items) ||
					/#\s*\[\s*(?:macro_use|no_link)\b[^\]]*\][^;{}]*$/.test(attribute)
				) {
					warn(root, "Rewrite this extern crate declaration and its imports manually");
					continue;
				}
				const prefix = mapPath([root]);
				const hasAlias = tokens[i + 3]?.text === "as";
				const alias = hasAlias ? tokens[i + 4]?.text : root.text;
				if (prefix && alias && !comments.some((c) => c.start >= token.end && c.end <= root.start)) {
					edits.push({
						start: token.start,
						end: root.end,
						text: `use ${prefix}${hasAlias ? "" : ` as ${alias}`}`,
					});
				} else if (prefix) {
					warn(root, "Rewrite this extern crate declaration manually");
				}
				i += hasAlias ? 4 : 2;
				continue;
			}
		}

		if (
			!identifier.test(token.text) ||
			pathIntroducers.has(token.text) ||
			tokens[i + 1]?.text !== "::"
		)
			continue;
		const macroVariable = tokens[i - 1]?.text === "$";
		const path = [token];
		while (tokens[i + 1]?.text === "::" && identifier.test(tokens[i + 2]?.text ?? "")) {
			path.push(tokens[i + 2]);
			i += 2;
		}
		if (macroVariable) continue;
		const prefix = mapPath(path);
		if (prefix) edits.push({ start: token.start, end: token.end, text: prefix });
	}

	return { text: applyEdits(source, edits), requirements, diagnostics };
}
