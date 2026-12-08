import path from "node:path";
import { findEnvReaderPaths } from "./source-scan.js";
import {
	ENV_AUTHORITY_RULE_IDS,
	ENV_MANIFEST_RELATIVE,
	ENV_TOML_RELATIVE,
	KEY_PATTERN,
	pathExists,
	pushViolation,
	readTextFile,
	REQUIRED_SECRETS_RELATIVE,
	type EnvAuthorityRuleId,
	type EnvAuthorityViolation,
} from "./types.js";

interface InvalidAuthorityLine {
	lineNumber: number;
	kind: "assignment" | "token";
	key?: string;
}

export interface ParsedKeyFile {
	keys: string[];
	duplicates: string[];
	invalidLines: InvalidAuthorityLine[];
}

function describeInvalidAuthorityLine(entry: InvalidAuthorityLine): string {
	if (entry.kind === "assignment") {
		return entry.key
			? `line ${entry.lineNumber}: ${entry.key} has a value; authority files are key lists`
			: `line ${entry.lineNumber} has a value; authority files are key lists`;
	}

	return `line ${entry.lineNumber} is not a KEY token`;
}

export function parseKeyFile(content: string): ParsedKeyFile {
	const keys: string[] = [];
	const seen = new Set<string>();
	const duplicates: string[] = [];
	const invalidLines: InvalidAuthorityLine[] = [];

	const rawLines = content.split(/\r?\n/);
	for (let index = 0; index < rawLines.length; index++) {
		const rawLine = rawLines[index];
		if (rawLine === undefined) continue;
		const lineNumber = index + 1;
		const withoutComment = rawLine.replace(/#.*$/, "");
		const line = withoutComment.trim();
		if (line.length === 0) continue;

		if (line.includes("=")) {
			const key = line.slice(0, line.indexOf("=")).trim();
			invalidLines.push({
				lineNumber,
				kind: "assignment",
				key: KEY_PATTERN.test(key) ? key : undefined,
			});
			continue;
		}

		if (!KEY_PATTERN.test(line)) {
			invalidLines.push({ lineNumber, kind: "token" });
			continue;
		}

		if (seen.has(line)) {
			duplicates.push(line);
			continue;
		}

		seen.add(line);
		keys.push(line);
	}

	return { keys, duplicates, invalidLines };
}

function recordParseViolations(
	violations: EnvAuthorityViolation[],
	relativePath: string,
	parsed: ParsedKeyFile,
	invalidRule: EnvAuthorityRuleId,
): void {
	const invalidLines = [...parsed.invalidLines].sort((a, b) => a.lineNumber - b.lineNumber);
	for (const entry of invalidLines) {
		pushViolation(violations, invalidRule, relativePath, describeInvalidAuthorityLine(entry));
	}

	for (const key of [...parsed.duplicates].sort((a, b) => a.localeCompare(b))) {
		pushViolation(violations, invalidRule, relativePath, `duplicate key ${key}`);
	}
}

export async function checkLegacyTxtAuthority(
	root: string,
	violations: EnvAuthorityViolation[],
): Promise<void> {
	const readerPaths = await findEnvReaderPaths(root);
	const firstReader = readerPaths[0];

	const manifestAbsolute = path.join(root, ENV_MANIFEST_RELATIVE);
	const requiredAbsolute = path.join(root, REQUIRED_SECRETS_RELATIVE);
	const manifestExists = await pathExists(manifestAbsolute);
	const requiredExists = await pathExists(requiredAbsolute);

	pushViolation(
		violations,
		ENV_AUTHORITY_RULE_IDS.LEGACY_MANIFEST_DEPRECATED,
		manifestExists ? ENV_MANIFEST_RELATIVE : REQUIRED_SECRETS_RELATIVE,
		`legacy .txt env authority is deprecated; run "underlay-env-authority migrate" to adopt ${ENV_TOML_RELATIVE}`,
		"warning",
	);

	if (!manifestExists) {
		const detail = firstReader
			? `runtime env reader at ${firstReader} has no ${ENV_MANIFEST_RELATIVE} authority`
			: `${ENV_MANIFEST_RELATIVE} is missing`;
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_MANIFEST_MISSING,
			ENV_MANIFEST_RELATIVE,
			detail,
		);
	}

	if (!requiredExists) {
		const detail = firstReader
			? `runtime env reader at ${firstReader} has no ${REQUIRED_SECRETS_RELATIVE} authority`
			: `${REQUIRED_SECRETS_RELATIVE} is missing`;
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.REQUIRED_SECRETS_MISSING,
			REQUIRED_SECRETS_RELATIVE,
			detail,
		);
	}

	let manifestKeys: string[] = [];
	if (manifestExists) {
		const content = await readTextFile(manifestAbsolute);
		if (content === undefined) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.ENV_MANIFEST_INVALID,
				ENV_MANIFEST_RELATIVE,
				"env manifest is unreadable",
			);
		} else {
			const parsed = parseKeyFile(content);
			recordParseViolations(
				violations,
				ENV_MANIFEST_RELATIVE,
				parsed,
				ENV_AUTHORITY_RULE_IDS.ENV_MANIFEST_INVALID,
			);
			manifestKeys = parsed.keys;
		}
	}

	if (requiredExists) {
		const content = await readTextFile(requiredAbsolute);
		if (content === undefined) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.REQUIRED_SECRETS_INVALID,
				REQUIRED_SECRETS_RELATIVE,
				"required-secrets file is unreadable",
			);
		} else {
			const parsed = parseKeyFile(content);
			recordParseViolations(
				violations,
				REQUIRED_SECRETS_RELATIVE,
				parsed,
				ENV_AUTHORITY_RULE_IDS.REQUIRED_SECRETS_INVALID,
			);

			if (manifestExists) {
				const manifestSet = new Set(manifestKeys);
				for (const key of parsed.keys) {
					if (!manifestSet.has(key)) {
						pushViolation(
							violations,
							ENV_AUTHORITY_RULE_IDS.REQUIRED_SECRET_UNDECLARED,
							REQUIRED_SECRETS_RELATIVE,
							`${key} is required but not declared in ${ENV_MANIFEST_RELATIVE}`,
						);
					}
				}
			}
		}
	}
}
