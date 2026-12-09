import { readdir, stat } from "node:fs/promises";
import path from "node:path";
import {
	ENV_AUTHORITY_RULE_IDS,
	ENV_TOML_RELATIVE,
	KEY_PATTERN,
	pushViolation,
	readTextFile,
	STANDARD_ENV_KEYS,
	type EnvAuthorityViolation,
	type ParsedEnvToml,
} from "./types.js";

const SOURCE_EXTENSIONS = new Set([".rs", ".ts", ".js", ".mjs", ".cjs", ".jsx", ".tsx", ".svelte"]);

const SKIP_DIR_NAMES = new Set([
	".git",
	"node_modules",
	"target",
	"dist",
	"build",
	".turbo",
	"coverage",
	".svelte-kit",
	".effigy",
	".cache",
	"tests",
	"test",
	"__tests__",
	"fixtures",
]);

const ENV_READER_PATTERNS = [
	/\bstd::env::/,
	/\benv::var(?:_os)?\s*\(/,
	/\b(?:option_)?env!\s*\(/,
	/\bEnvKey::(?:string|bool|integer|list|secret|alias)\s*\(/,
	/\bprocess\.env\b/,
	/\bBun\.env\b/,
	/\bimport\.meta\.env\b/,
	/\$env\/(?:static|dynamic)\/(?:private|public)/,
	/\$app\/env\/(?:private|public)/,
];

/** Built-in platform / toolchain / runtime env vars that do not need declaration. */
const BUILTIN_PLATFORM_KEYS = new Set([
	"PATH",
	"HOME",
	"USER",
	"LOGNAME",
	"SHELL",
	"TERM",
	"LANG",
	"LC_ALL",
	"LC_CTYPE",
	"TZ",
	"PWD",
	"OLDPWD",
	"TMPDIR",
	"TMP",
	"TEMP",
	"CI",
	"GITHUB_ACTIONS",
	"GITHUB_SHA",
	"GITHUB_REF",
	"GITHUB_WORKFLOW",
	"NODE_ENV",
	"BUN_ENV",
	"RUST_LOG",
	"RUST_BACKTRACE",
	"NO_COLOR",
	"FORCE_COLOR",
	"COLORTERM",
	"CLICOLOR",
	"CLICOLOR_FORCE",
	"XDG_CONFIG_HOME",
	"XDG_DATA_HOME",
	"XDG_CACHE_HOME",
	"XDG_STATE_HOME",
	"XDG_RUNTIME_DIR",
	"OUT_DIR",
	"TARGET",
	"OPT_LEVEL",
	"PROFILE",
	"DEBUG",
	"NUM_JOBS",
	"USERPROFILE",
	"VITEST",
]);

const BUILTIN_PLATFORM_PREFIXES = ["CARGO_", "RUSTC_", "RUSTUP_"];
const VITE_IMPORT_META_BUILTINS = new Set(["MODE", "BASE_URL", "PROD", "DEV", "SSR"]);

export function isBuiltinPlatformKey(key: string): boolean {
	if (BUILTIN_PLATFORM_KEYS.has(key)) return true;
	return BUILTIN_PLATFORM_PREFIXES.some((prefix) => key.startsWith(prefix));
}

function isSkippedDir(name: string): boolean {
	return SKIP_DIR_NAMES.has(name);
}

function isSourceFile(fileName: string): boolean {
	if (fileName.endsWith(".d.ts")) return false;
	return SOURCE_EXTENSIONS.has(path.extname(fileName));
}

function isTestOrFixtureFile(fileName: string): boolean {
	return (
		/\.(test|spec)\.[cm]?[jt]sx?$/.test(fileName) ||
		/_tests?\.rs$/.test(fileName) ||
		/\.test\.rs$/.test(fileName) ||
		fileName === "tests.rs"
	);
}

function codeWithoutComments(content: string): string {
	return content
		.replace(/\/\*[\s\S]*?\*\//g, " ")
		.replace(/<!--[\s\S]*?-->/g, " ")
		.replace(/(^|[^:])\/\/.*$/gm, "$1");
}

function stripBlockCommentsPreservingLines(content: string): string {
	return content
		.replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, " "))
		.replace(/<!--[\s\S]*?-->/g, (match) => match.replace(/[^\n]/g, " "));
}

function stripLineComment(line: string): string {
	let inSingle = false;
	let inDouble = false;
	let inBacktick = false;
	let escaped = false;
	for (let i = 0; i < line.length; i++) {
		const ch = line[i];
		if (escaped) {
			escaped = false;
			continue;
		}
		if (ch === "\\") {
			escaped = true;
			continue;
		}
		if (!inDouble && !inBacktick && ch === "'") {
			inSingle = !inSingle;
			continue;
		}
		if (!inSingle && !inBacktick && ch === '"') {
			inDouble = !inDouble;
			continue;
		}
		if (!inSingle && !inDouble && ch === "`") {
			inBacktick = !inBacktick;
			continue;
		}
		if (!inSingle && !inDouble && !inBacktick && ch === "/" && line[i + 1] === "/") {
			return line.slice(0, i);
		}
	}
	return line;
}

/**
 * Parses an annotation naming dynamic keys on the current or preceding line:
 * `// env-authority: keys KEY_A, KEY_B`
 */
function parseAnnotationKeys(line: string | undefined): string[] | undefined {
	if (!line) return undefined;
	const match = /env-authority:\s*keys\s+([A-Za-z0-9_,\s]+)/.exec(line);
	if (!match?.[1]) return undefined;
	const keys = match[1]
		.split(/[\s,]+/)
		.map((part) => part.trim())
		.filter((part) => KEY_PATTERN.test(part));
	return keys.length > 0 ? keys : undefined;
}

export function looksLikeEnvReader(content: string): boolean {
	const code = codeWithoutComments(content);
	return ENV_READER_PATTERNS.some((pattern) => pattern.test(code));
}

export async function collectSourceFiles(root: string, scanSources?: string[]): Promise<string[]> {
	const found = new Set<string>();

	async function walk(relative: string): Promise<void> {
		const dirPath = relative ? path.join(root, relative) : root;
		let entries;
		try {
			entries = await readdir(dirPath, { withFileTypes: true });
		} catch {
			return;
		}

		for (const entry of entries) {
			if (isSkippedDir(entry.name)) continue;

			const entryRelative = relative ? `${relative}/${entry.name}` : entry.name;
			if (entry.isDirectory()) {
				await walk(entryRelative);
				continue;
			}

			if (!entry.isFile() || !isSourceFile(entry.name) || isTestOrFixtureFile(entry.name)) {
				continue;
			}

			found.add(entryRelative.replace(/\\/g, "/"));
		}
	}

	if (!scanSources || scanSources.length === 0) {
		await walk("");
	} else {
		for (const sourceRoot of scanSources) {
			const normalized = sourceRoot.replace(/^\.\//, "").replace(/\/+$/, "");
			const abs = path.join(root, normalized);
			try {
				const info = await stat(abs);
				if (info.isDirectory()) {
					await walk(normalized);
				} else if (
					info.isFile() &&
					isSourceFile(path.basename(normalized)) &&
					!isTestOrFixtureFile(path.basename(normalized))
				) {
					found.add(normalized.replace(/\\/g, "/"));
				}
			} catch {
				// Missing scan source directory is ignored unless files exist.
			}
		}
	}

	return [...found].sort((a, b) => a.localeCompare(b));
}

export async function findEnvReaderPaths(root: string): Promise<string[]> {
	const files = await collectSourceFiles(root);
	const readers: string[] = [];
	for (const relative of files) {
		const content = await readTextFile(path.join(root, relative));
		if (content && looksLikeEnvReader(content)) {
			readers.push(relative);
		}
	}
	return readers;
}

export interface SourceScanResult {
	referencedKeys: Set<string>;
}

function recordKeyRead(
	key: string,
	relativePath: string,
	lineNumber: number,
	parsed: ParsedEnvToml,
	referencedKeys: Set<string>,
	violations: EnvAuthorityViolation[],
): void {
	if (isBuiltinPlatformKey(key)) return;
	const canonical = parsed.aliasToCanonical.get(key) ?? key;
	referencedKeys.add(canonical);
	if (!parsed.keys.has(canonical)) {
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.UNDECLARED_SOURCE_READ,
			relativePath,
			`line ${lineNumber}: reads undeclared key ${key}`,
		);
	}
}

// Lexical names can occur in different modules. Resolve only unambiguous values.
function rustConstants(contents: readonly string[]): Map<string, string> {
	const values = new Map<string, Set<string>>();
	for (const content of contents) {
		const production = content.split(/^\s*#\[cfg\(test\)\]/m)[0] ?? "";
		const code = stripBlockCommentsPreservingLines(production)
			.split(/\r?\n/)
			.map(stripLineComment)
			.join("\n");
		const pattern =
			/\bconst\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*&(?:'static\s+)?str\s*=\s*"([A-Za-z_][A-Za-z0-9_]*)"\s*;/g;
		for (const match of code.matchAll(pattern)) {
			const [, name, key] = match;
			if (!name || !key) continue;
			const keys = values.get(name) ?? new Set<string>();
			keys.add(key);
			values.set(name, keys);
		}
	}
	return new Map(
		[...values].flatMap(([name, keys]) => (keys.size === 1 ? [[name, [...keys][0]!]] : [])),
	);
}

function rustKeyArgument(arg: string, constants: ReadonlyMap<string, string>): string | undefined {
	const literal = /^"([A-Za-z_][A-Za-z0-9_]*)"$/.exec(arg.trim());
	if (literal) return literal[1];
	const name = /^(?:[A-Za-z_][A-Za-z0-9_]*::)*([A-Za-z_][A-Za-z0-9_]*)$/.exec(arg.trim());
	return name?.[1] ? constants.get(name[1]) : undefined;
}

function scanRustFile(
	relativePath: string,
	content: string,
	constants: ReadonlyMap<string, string>,
	parsed: ParsedEnvToml,
	referencedKeys: Set<string>,
	violations: EnvAuthorityViolation[],
): void {
	// Skip inline #[cfg(test)] mod tests { ... } blocks at the end of a Rust file.
	const cfgTestIndex = content.search(/^\s*#\[cfg\(test\)\]/m);
	const productionContent = cfgTestIndex === -1 ? content : content.slice(0, cfgTestIndex);
	const cleaned = stripBlockCommentsPreservingLines(productionContent);
	const lines = cleaned.split(/\r?\n/);

	for (let i = 0; i < lines.length; i++) {
		const rawLine = lines[i] ?? "";
		const lineNumber = i + 1;
		const code = stripLineComment(rawLine);
		const annotated = parseAnnotationKeys(rawLine) ?? parseAnnotationKeys(lines[i - 1]);

		// Literal env::var("KEY"), std::env::var_os("KEY"), env!("KEY"), option_env!("KEY")
		const rustEnvCall = /\b(?:(?:std::)?env::var(?:_os)?|(?:option_)?env!)\s*\(\s*([^)]*)\)/g;
		let match: RegExpExecArray | null;
		while ((match = rustEnvCall.exec(code)) !== null) {
			const arg = (match[1] ?? "").trim();
			const key = rustKeyArgument(arg.split(",")[0] ?? "", constants);
			if (key) {
				recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
			} else if (annotated) {
				for (const key of annotated) {
					recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
				}
			} else {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.DYNAMIC_ENV_READ_UNANNOTATED,
					relativePath,
					`line ${lineNumber}: dynamic env read requires // env-authority: keys ... annotation`,
				);
			}
		}

		// Resolve literals and const paths in both constructor and alias arguments.
		const envKey = /\bEnvKey::(string|bool|integer|list|secret|alias)\s*\(\s*([^)]*)\)/g;
		while ((match = envKey.exec(code)) !== null) {
			for (const arg of (match[2] ?? "").split(",").slice(0, match[1] === "alias" ? 2 : 1)) {
				const key = rustKeyArgument(arg, constants);
				if (key) recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
			}
		}
	}
}

function scanTsOrSvelteFile(
	relativePath: string,
	content: string,
	parsed: ParsedEnvToml,
	referencedKeys: Set<string>,
	violations: EnvAuthorityViolation[],
): void {
	const cleaned = stripBlockCommentsPreservingLines(content);
	const lines = cleaned.split(/\r?\n/);

	// Track SvelteKit `$env/dynamic/*` imported object names (e.g. `import { env } from "$env/dynamic/private"`).
	const dynamicEnvBindings = new Set<string>();

	for (let i = 0; i < lines.length; i++) {
		const rawLine = lines[i] ?? "";
		const lineNumber = i + 1;
		const code = stripLineComment(rawLine);
		const annotated = parseAnnotationKeys(rawLine) ?? parseAnnotationKeys(lines[i - 1]);

		// SvelteKit static imports: import { FOO, BAR as bar } from "$env/static/private" | "$env/static/public"
		// and "$app/env/private" | "$app/env/public"
		const staticImport =
			/\bimport\s*\{([^}]+)\}\s*from\s*["'](?:\$env\/static|\$app\/env)\/(?:private|public)["']/g;
		let match: RegExpExecArray | null;
		while ((match = staticImport.exec(code)) !== null) {
			const specifiers = (match[1] ?? "").split(",");
			for (const spec of specifiers) {
				const trimmed = spec.trim().replace(/^type\s+/, "");
				const key = trimmed.split(/\s+as\s+/)[0]?.trim();
				if (key && KEY_PATTERN.test(key)) {
					recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
				}
			}
		}

		// SvelteKit namespace imports: import * as privateEnv from "$app/env/private" | "$env/static/private"
		const namespaceImport =
			/\bimport\s*\*\s*as\s+([A-Za-z_][A-Za-z0-9_]*)\s+from\s*["'](?:\$env\/(?:static|dynamic)|\$app\/env)\/(?:private|public)["']/g;
		while ((match = namespaceImport.exec(code)) !== null) {
			if (match[1] && KEY_PATTERN.test(match[1])) {
				dynamicEnvBindings.add(match[1]);
			}
		}

		// SvelteKit dynamic imports: import { env } from "$env/dynamic/private" (or `env as privateEnv`)
		const dynamicImport =
			/\bimport\s*\{([^}]+)\}\s*from\s*["']\$env\/dynamic\/(?:private|public)["']/g;
		while ((match = dynamicImport.exec(code)) !== null) {
			const specifiers = (match[1] ?? "").split(",");
			for (const spec of specifiers) {
				const parts = spec.trim().split(/\s+as\s+/);
				const localName = (parts[1] ?? parts[0])?.trim();
				if (localName && KEY_PATTERN.test(localName)) {
					dynamicEnvBindings.add(localName);
				}
			}
		}

		// Property access (including optional chaining): process.env.KEY, process.env?.KEY, Bun.env?.KEY, import.meta.env?.KEY
		const dotAccess = /\b(process\.env|Bun\.env|import\.meta\.env)\??\.([A-Za-z_][A-Za-z0-9_]*)\b/g;
		while ((match = dotAccess.exec(code)) !== null) {
			const obj = match[1];
			const key = match[2];
			if (!key) continue;
			if (obj === "import.meta.env" && VITE_IMPORT_META_BUILTINS.has(key)) continue;
			recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
		}

		// Bracket access (including optional chaining): process.env["KEY"], process.env?.["KEY"], process.env?.[expr]
		const bracketAccess = /\b(process\.env|Bun\.env|import\.meta\.env)(?:\?\.)?\s*\[\s*([^\]]+)\]/g;
		while ((match = bracketAccess.exec(code)) !== null) {
			const obj = match[1];
			const expr = (match[2] ?? "").trim();
			const literal = /^["']([A-Za-z_][A-Za-z0-9_]*)["']$/.exec(expr);
			if (literal?.[1]) {
				if (obj === "import.meta.env" && VITE_IMPORT_META_BUILTINS.has(literal[1])) continue;
				recordKeyRead(literal[1], relativePath, lineNumber, parsed, referencedKeys, violations);
			} else if (annotated) {
				for (const key of annotated) {
					recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
				}
			} else {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.DYNAMIC_ENV_READ_UNANNOTATED,
					relativePath,
					`line ${lineNumber}: dynamic ${obj}[] read requires // env-authority: keys ... annotation`,
				);
			}
		}

		// Destructuring: const { KEY_A, KEY_B: b, ...rest } = process.env
		const destructure = /\{([^}]+)\}\s*=\s*(?:process\.env|Bun\.env|import\.meta\.env)\b/g;
		while ((match = destructure.exec(code)) !== null) {
			const entries = (match[1] ?? "").split(",");
			for (const entry of entries) {
				const trimmed = entry.trim();
				if (trimmed.startsWith("...")) {
					const restName = trimmed.slice(3).trim();
					if (KEY_PATTERN.test(restName)) {
						dynamicEnvBindings.add(restName);
					}
					continue;
				}
				const key = trimmed.split(/[:=\s]/)[0]?.trim();
				if (key && KEY_PATTERN.test(key)) {
					recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
				}
			}
		}

		// Aliasing the env object directly: const envObj = process.env (without property/bracket access)
		const aliasAssign =
			/\b(?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:process\.env|Bun\.env|import\.meta\.env)\b(?!\s*(?:\??\.|\[))/g;
		while ((match = aliasAssign.exec(code)) !== null) {
			if (match[1] && KEY_PATTERN.test(match[1])) {
				dynamicEnvBindings.add(match[1]);
			}
		}

		// Bare-object dynamic reads: Object.keys/values/entries/getOwnPropertyNames(process.env),
		// Reflect.ownKeys(process.env), { ...process.env }, for (... in process.env)
		const bareObjectTargets = [
			"process\\.env",
			"Bun\\.env",
			"import\\.meta\\.env",
			...[...dynamicEnvBindings].map((b) => b.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")),
		];
		const bareTargetUnion = bareObjectTargets.join("|");
		const bareObjectRead = new RegExp(
			`(?:(?:Object\\.(?:keys|values|entries|getOwnPropertyNames)|Reflect\\.ownKeys)\\s*\\(\\s*(${bareTargetUnion})\\s*\\)|\\.\\.\\.(${bareTargetUnion})\\b(?!\\s*(?:\\??\\.|\\[))|\\bin\\s+(${bareTargetUnion})\\b(?!\\s*(?:\\??\\.|\\[)))`,
			"g",
		);
		while ((match = bareObjectRead.exec(code)) !== null) {
			const target = match[1] ?? match[2] ?? match[3] ?? "env";
			if (annotated) {
				for (const key of annotated) {
					recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
				}
			} else {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.DYNAMIC_ENV_READ_UNANNOTATED,
					relativePath,
					`line ${lineNumber}: dynamic ${target} object enumeration/spread requires // env-authority: keys ... annotation`,
				);
			}
		}

		// SvelteKit / aliased dynamic env object reads: env.KEY, env?.KEY, env["KEY"], env?.["KEY"], env[expr]
		for (const binding of dynamicEnvBindings) {
			const dynDot = new RegExp(`\\b${binding}\\??\\.([A-Za-z_][A-Za-z0-9_]*)\\b`, "g");
			while ((match = dynDot.exec(code)) !== null) {
				if (match[1]) {
					recordKeyRead(match[1], relativePath, lineNumber, parsed, referencedKeys, violations);
				}
			}
			const dynBracket = new RegExp(`\\b${binding}(?:\\?\\.)?\\s*\\[\\s*([^\\]]+)\\]`, "g");
			while ((match = dynBracket.exec(code)) !== null) {
				const expr = (match[1] ?? "").trim();
				const literal = /^["']([A-Za-z_][A-Za-z0-9_]*)["']$/.exec(expr);
				if (literal?.[1]) {
					recordKeyRead(literal[1], relativePath, lineNumber, parsed, referencedKeys, violations);
				} else if (annotated) {
					for (const key of annotated) {
						recordKeyRead(key, relativePath, lineNumber, parsed, referencedKeys, violations);
					}
				} else {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.DYNAMIC_ENV_READ_UNANNOTATED,
						relativePath,
						`line ${lineNumber}: dynamic ${binding}[] read requires // env-authority: keys ... annotation`,
					);
				}
			}
		}
	}
}

export async function findSourceKeyFiles(root: string): Promise<Map<string, Set<string>>> {
	const files = await collectSourceFiles(root);
	const keyToFiles = new Map<string, Set<string>>();
	const dummyParsed: ParsedEnvToml = {
		version: 1,
		scan: {},
		blueprintServices: {},
		keys: new Map(),
		aliasToCanonical: new Map(),
	};

	const sources = await Promise.all(
		files.map(async (file) => [file, await readTextFile(path.join(root, file))] as const),
	);
	const constants = rustConstants(
		sources
			.filter(([file]) => file.endsWith(".rs"))
			.flatMap(([, content]) => (content ? [content] : [])),
	);
	for (const [relativePath, content] of sources) {
		if (!content) continue;
		const referenced = new Set<string>();
		const ignoredViolations: EnvAuthorityViolation[] = [];
		if (relativePath.endsWith(".rs")) {
			scanRustFile(relativePath, content, constants, dummyParsed, referenced, ignoredViolations);
		} else {
			scanTsOrSvelteFile(relativePath, content, dummyParsed, referenced, ignoredViolations);
		}
		for (const key of referenced) {
			let set = keyToFiles.get(key);
			if (!set) {
				set = new Set();
				keyToFiles.set(key, set);
			}
			set.add(relativePath);
		}
	}

	return keyToFiles;
}

export async function checkSourceReadsAndUnused(
	root: string,
	parsed: ParsedEnvToml,
	violations: EnvAuthorityViolation[],
): Promise<SourceScanResult> {
	const files = await collectSourceFiles(root, parsed.scan.sources);
	const referencedKeys = new Set<string>();

	const sources = await Promise.all(
		files.map(async (file) => [file, await readTextFile(path.join(root, file))] as const),
	);
	const constants = rustConstants(
		sources
			.filter(([file]) => file.endsWith(".rs"))
			.flatMap(([, content]) => (content ? [content] : [])),
	);
	for (const [relativePath, content] of sources) {
		if (!content) continue;
		if (relativePath.endsWith(".rs")) {
			scanRustFile(relativePath, content, constants, parsed, referencedKeys, violations);
		} else {
			scanTsOrSvelteFile(relativePath, content, parsed, referencedKeys, violations);
		}
	}

	// Rule 3: declared but never read -> warning.
	// Standard Underlay keys are read inside underlay-config, and tooling keys are
	// consumed by external scripts/CI rather than application sources.
	for (const [keyName, decl] of parsed.keys) {
		if (decl.class === "tooling") continue;
		if (STANDARD_ENV_KEYS.has(keyName)) continue;
		if (!referencedKeys.has(keyName)) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.DECLARED_KEY_UNUSED,
				ENV_TOML_RELATIVE,
				`${keyName} is declared in ${ENV_TOML_RELATIVE} but never read in scanned sources`,
				"warning",
			);
		}
	}

	return { referencedKeys };
}
