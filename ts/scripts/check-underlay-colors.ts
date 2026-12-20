import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

type ColorRule = {
	poodle: string;
	mix?: boolean;
};

const COLOR_RULES: Record<string, ColorRule> = {
	text: { poodle: "--poodle-color-text-primary" },
	"text-muted": { poodle: "--poodle-color-text-secondary" },
	accent: { poodle: "--poodle-color-accent-text" },
	focus: { poodle: "--poodle-color-accent-focusRing" },
	danger: { poodle: "--poodle-color-status-danger" },
	"danger-bg": { poodle: "--poodle-color-status-dangerFill" },
	"danger-border": { poodle: "--poodle-color-status-danger", mix: true },
	"danger-solid": { poodle: "--poodle-color-status-dangerSolid" },
	"on-danger": { poodle: "--poodle-color-status-dangerOn" },
	"success-bg": { poodle: "--poodle-color-status-successFill" },
	"warning-bg": { poodle: "--poodle-color-status-warningFill" },
	"warning-border": { poodle: "--poodle-color-status-warning", mix: true },
	border: { poodle: "--poodle-color-border-subtle" },
	"surface-muted": { poodle: "--poodle-color-fill-rest" },
	"field-bg": { poodle: "--poodle-color-fill-rest" },
	"field-bg-hover": { poodle: "--poodle-color-fill-hover" },
	"hover-bg": { poodle: "--poodle-color-fill-hover" },
	"accent-tint-bg": { poodle: "--poodle-color-select-accentSubtle" },
};

const fixedColorPattern = /#[0-9a-fA-F]{3,8}\b|\brgba?\s*\(|\bhsla?\s*\(/g;
const namedColorPattern =
	/\b(?:white|black|red|green|blue|yellow|orange|purple|gray|grey|teal|pink|violet|indigo|cyan|magenta|brown)\b/i;

export type ColorViolation = {
	file: string;
	line: number;
	message: string;
};

function stripComments(text: string): string {
	return text
		.replace(/\/\*[\s\S]*?\*\//g, (comment) => comment.replace(/[^\n]/g, " "))
		.replace(/<!--[\s\S]*?-->/g, (comment) => comment.replace(/[^\n]/g, " "))
		.replace(
			/(^|[^:])\/\/[^\n]*/g,
			(match, prefix: string) => prefix + " ".repeat(match.length - prefix.length),
		);
}

function lineNumberAt(text: string, index: number): number {
	let line = 1;
	for (let i = 0; i < index; i += 1) {
		if (text.charCodeAt(i) === 10) line += 1;
	}
	return line;
}

function listSourceFiles(root: string): string[] {
	const srcRoot = path.join(root, "ts", "src");
	if (!fs.existsSync(srcRoot)) return [];
	const files: string[] = [];
	const walk = (dir: string): void => {
		for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
			const full = path.join(dir, entry.name);
			if (entry.isDirectory()) {
				walk(full);
				continue;
			}
			if (entry.isFile() && /\.(?:svelte|css|ts|js)$/.test(entry.name)) {
				files.push(full);
			}
		}
	};
	walk(srcRoot);
	return files;
}

function splitTopLevel(value: string, separator: string): string[] {
	const parts: string[] = [];
	let depth = 0;
	let start = 0;
	for (let i = 0; i < value.length; i += 1) {
		const char = value[i];
		if (char === "(") depth += 1;
		else if (char === ")") depth -= 1;
		else if (char === separator && depth === 0) {
			parts.push(value.slice(start, i));
			start = i + 1;
		}
	}
	parts.push(value.slice(start));
	return parts;
}

function hasFixedColor(value: string): boolean {
	fixedColorPattern.lastIndex = 0;
	return fixedColorPattern.test(value);
}

function allowedFixedColor(relativeFile: string, line: string): boolean {
	if (
		relativeFile === "ts/src/styles/tokens.css" &&
		/--underlay-(?:shadow-|admin-nav-badge-)/.test(line)
	) {
		return true;
	}
	if (
		relativeFile === "ts/src/templates/AdminUserMenu.svelte" &&
		line.includes("--underlay-admin-nav-badge-overview")
	) {
		return true;
	}
	if (relativeFile === "ts/src/templates/MediaPreviewTab.svelte" && /box-shadow\s*:/.test(line)) {
		return true;
	}
	return false;
}

function scanUnderlayReads(text: string, relativeFile: string, violations: ColorViolation[]): void {
	const definitionPattern = /(--underlay-color-[a-zA-Z0-9-]+)\s*:/g;
	for (const match of text.matchAll(definitionPattern)) {
		violations.push({
			file: relativeFile,
			line: lineNumberAt(text, match.index ?? 0),
			message: `defines ${match[1]}; Underlay components must read Poodle defaults directly`,
		});
	}

	let index = 0;
	while (true) {
		const start = text.indexOf("var(", index);
		if (start === -1) break;
		let cursor = start + 4;
		let depth = 1;
		while (cursor < text.length && depth > 0) {
			const char = text[cursor];
			if (char === "(") depth += 1;
			else if (char === ")") depth -= 1;
			cursor += 1;
		}
		if (depth !== 0) break;
		const inner = text.slice(start + 4, cursor - 1);
		const parts = splitTopLevel(inner, ",");
		const first = parts[0]?.trim() ?? "";
		if (!first.startsWith("--underlay-color-")) {
			index = start + 4;
			continue;
		}
		const name = first.slice("--underlay-color-".length);
		const line = lineNumberAt(text, start);
		const rule = COLOR_RULES[name];
		if (!rule) {
			violations.push({
				file: relativeFile,
				line,
				message: `reads --underlay-color-${name}, which is outside the colour table`,
			});
			index = cursor;
			continue;
		}
		const fallback = parts.slice(1).join(",").trim();
		if (!fallback) {
			violations.push({
				file: relativeFile,
				line,
				message: `reads --underlay-color-${name} without its Poodle default (${rule.poodle})`,
			});
			index = cursor;
			continue;
		}
		if (hasFixedColor(fallback)) {
			violations.push({
				file: relativeFile,
				line,
				message: `reads --underlay-color-${name} with a fixed colour fallback; use ${rule.poodle}`,
			});
		}
		if (!fallback.includes(rule.poodle)) {
			violations.push({
				file: relativeFile,
				line,
				message: `reads --underlay-color-${name} with the wrong Poodle default; expected ${rule.poodle}`,
			});
		} else if (rule.mix && !fallback.includes("color-mix(")) {
			violations.push({
				file: relativeFile,
				line,
				message: `reads --underlay-color-${name} without a color-mix default of ${rule.poodle}`,
			});
		}
		index = cursor;
	}
}

function scanFixedColors(text: string, relativeFile: string, violations: ColorViolation[]): void {
	const lines = text.split("\n");
	for (let index = 0; index < lines.length; index += 1) {
		const line = lines[index];
		const trimmed = line.trim();
		if (
			trimmed.startsWith("*") ||
			trimmed.startsWith("/*") ||
			trimmed.startsWith("//") ||
			trimmed.startsWith("<!--")
		) {
			continue;
		}
		fixedColorPattern.lastIndex = 0;
		if (!fixedColorPattern.test(line)) continue;
		if (allowedFixedColor(relativeFile, line)) continue;
		violations.push({
			file: relativeFile,
			line: index + 1,
			message:
				"uses a fixed colour; read a Poodle colour through an allowed --underlay-color-* name",
		});
	}
}

function scanNamedCssColors(
	text: string,
	relativeFile: string,
	violations: ColorViolation[],
): void {
	const styleBlocks: Array<{ content: string; offset: number }> = [];
	if (relativeFile.endsWith(".css")) {
		styleBlocks.push({ content: text, offset: 0 });
	} else if (relativeFile.endsWith(".svelte")) {
		for (const match of text.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)) {
			const content = match[1] ?? "";
			const contentOffset = (match.index ?? 0) + match[0].indexOf(content);
			styleBlocks.push({ content, offset: contentOffset });
		}
	}
	for (const block of styleBlocks) {
		const withoutComments = block.content.replace(/\/\*[\s\S]*?\*\//g, (comment) =>
			comment.replace(/[^\n]/g, " "),
		);
		const declarationPattern = /([a-zA-Z-]+)\s*:\s*([^;{}]+)(?=[;}])/g;
		for (const match of withoutComments.matchAll(declarationPattern)) {
			const property = match[1] ?? "";
			const value = match[2] ?? "";
			if (
				!/(?:color|background|border|outline|shadow|fill|stroke)/i.test(property) ||
				!namedColorPattern.test(value)
			) {
				continue;
			}
			const absoluteIndex = block.offset + (match.index ?? 0);
			violations.push({
				file: relativeFile,
				line: lineNumberAt(text, absoluteIndex),
				message: `uses a fixed named colour in ${property}; read a Poodle colour instead`,
			});
		}
	}
}

export function scanRoot(root: string): ColorViolation[] {
	const violations: ColorViolation[] = [];
	for (const file of listSourceFiles(root)) {
		const relativeFile = path.relative(root, file).split(path.sep).join("/");
		const text = stripComments(fs.readFileSync(file, "utf8"));
		scanUnderlayReads(text, relativeFile, violations);
		scanFixedColors(text, relativeFile, violations);
		scanNamedCssColors(text, relativeFile, violations);
	}
	return violations;
}

const scriptPath = fileURLToPath(import.meta.url);
const isMain = process.argv[1] && path.resolve(process.argv[1]) === scriptPath;
if (isMain) {
	const repoRoot = path.resolve(path.dirname(scriptPath), "..", "..");
	const violations = scanRoot(repoRoot);
	if (violations.length > 0) {
		console.error("Underlay colour check failed:");
		for (const violation of violations) {
			console.error(`- ${violation.file}:${violation.line} ${violation.message}`);
		}
		process.exit(1);
	}
	console.log("Underlay colour check passed.");
}
