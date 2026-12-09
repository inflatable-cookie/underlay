import path from "node:path";
import { parse as parseToml } from "smol-toml";
import {
	ENV_AUTHORITY_RULE_IDS,
	ENV_TOML_RELATIVE,
	isPlainObject,
	isStringArray,
	pathExists,
	pushViolation,
	readTextFile,
	type EnvAuthorityViolation,
	type ParsedEnvToml,
} from "./types.js";

export interface SecretsManifestEntry {
	key: string;
	required?: boolean;
	targets: string[];
	description?: string;
	sourcePath: string;
}

export async function resolveSecretsManifestPaths(
	root: string,
	configured?: string | string[],
): Promise<{ paths: string[]; explicit: boolean }> {
	if (configured !== undefined) {
		const list = Array.isArray(configured) ? configured : [configured];
		return {
			paths: list.map((item) => item.replace(/^\.\//, "")),
			explicit: true,
		};
	}

	const infraSecrets = "infra/secrets.toml";
	if (await pathExists(path.join(root, infraSecrets))) {
		return { paths: [infraSecrets], explicit: false };
	}

	const effigyToml = "effigy.toml";
	const effigyContent = await readTextFile(path.join(root, effigyToml));
	if (effigyContent) {
		try {
			const parsed = parseToml(effigyContent);
			if (
				isPlainObject(parsed) &&
				isPlainObject(parsed.secrets) &&
				isPlainObject(parsed.secrets.keys)
			) {
				return { paths: [effigyToml], explicit: false };
			}
		} catch {
			// Ignore unrelated effigy.toml parse errors unless explicitly configured.
		}
	}

	return { paths: [], explicit: false };
}

export async function parseSecretsManifestFiles(
	root: string,
	relativePaths: string[],
	explicit: boolean,
	violations?: EnvAuthorityViolation[],
): Promise<Map<string, SecretsManifestEntry>> {
	const entries = new Map<string, SecretsManifestEntry>();

	for (const relativePath of relativePaths) {
		const content = await readTextFile(path.join(root, relativePath));
		if (content === undefined) {
			if (explicit && violations) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_MISSING,
					relativePath,
					`configured secrets manifest ${relativePath} does not exist`,
				);
			}
			continue;
		}

		let raw: unknown;
		try {
			raw = parseToml(content);
		} catch (error) {
			if (violations) {
				const message = error instanceof Error ? error.message : "invalid TOML";
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_INVALID,
					relativePath,
					`failed to parse TOML: ${message}`,
				);
			}
			continue;
		}

		if (!isPlainObject(raw)) continue;
		const secrets = raw.secrets;
		if (!isPlainObject(secrets)) continue;
		const keysTable = secrets.keys;
		if (!isPlainObject(keysTable)) continue;

		for (const [rawKey, value] of Object.entries(keysTable)) {
			const key = rawKey.toUpperCase();
			if (!isPlainObject(value)) {
				if (violations) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_INVALID,
						relativePath,
						`[secrets.keys.${rawKey}] must be a table`,
					);
				}
				continue;
			}

			const targets = isStringArray(value.targets)
				? [...new Set(value.targets.map((t) => t.trim()).filter(Boolean))].sort()
				: [];
			const required = typeof value.required === "boolean" ? value.required : undefined;
			const description = typeof value.description === "string" ? value.description : undefined;

			entries.set(key, {
				key,
				required,
				targets,
				description,
				sourcePath: relativePath,
			});
		}
	}

	return entries;
}

export async function checkSecretsManifestAgreement(
	root: string,
	parsed: ParsedEnvToml,
	violations: EnvAuthorityViolation[],
): Promise<void> {
	const { paths, explicit } = await resolveSecretsManifestPaths(root, parsed.scan.secrets);
	const manifestEntries = await parseSecretsManifestFiles(root, paths, explicit, violations);

	// Direction 1: Every key in secrets manifest must exist in env.toml with class = "secret"
	// and matching vault_targets.
	for (const [key, manifestEntry] of manifestEntries) {
		const canonical = parsed.aliasToCanonical.get(key) ?? key;
		const decl = parsed.keys.get(canonical);
		if (!decl) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_UNDECLARED,
				manifestEntry.sourcePath,
				`${key} is declared in ${manifestEntry.sourcePath} but missing from ${ENV_TOML_RELATIVE}`,
			);
			continue;
		}

		if (decl.class !== "secret") {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_UNDECLARED,
				manifestEntry.sourcePath,
				`${key} is in ${manifestEntry.sourcePath} but has class "${decl.class}" instead of "secret" in ${ENV_TOML_RELATIVE}`,
			);
			continue;
		}

		const envTargets = [...new Set(decl.vaultTargets)].sort();
		if (envTargets.join(",") !== manifestEntry.targets.join(",")) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_TARGET_MISMATCH,
				manifestEntry.sourcePath,
				`${key} vault targets differ: ${ENV_TOML_RELATIVE} has [${envTargets.join(", ")}], ${manifestEntry.sourcePath} has [${manifestEntry.targets.join(", ")}]`,
			);
		}
	}

	// Direction 2: Every key in env.toml with non-empty vault_targets must exist in the secrets manifest.
	const manifestLabel = paths[0] ?? "infra/secrets.toml";
	for (const [keyName, decl] of parsed.keys) {
		if (decl.vaultTargets.length === 0) continue;
		const matched =
			manifestEntries.has(keyName) || decl.aliases.some((alias) => manifestEntries.has(alias));
		if (!matched) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.SECRETS_MANIFEST_MISSING_KEY,
				ENV_TOML_RELATIVE,
				`${keyName} declares vault_targets [${decl.vaultTargets.join(", ")}] but is missing from ${manifestLabel}`,
			);
		}
	}
}
