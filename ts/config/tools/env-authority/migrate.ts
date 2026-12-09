import path from "node:path";
import { resolveBlueprintPaths } from "./blueprints.js";
import { parseKeyFile } from "./legacy.js";
import { parseSecretsManifestFiles, resolveSecretsManifestPaths } from "./secrets-manifest.js";
import {
	ENV_MANIFEST_RELATIVE,
	readTextFile,
	REQUIRED_SECRETS_RELATIVE,
	STANDARD_ENV_KEYS,
	type EnvKeyClass,
} from "./types.js";

const SECRET_NAME_HINT =
	/(?:_SECRET|_PASSWORD|_TOKEN|_PRIVATE_KEY|_API_KEY|_DSN|_MAC|_ENCRYPTION_KEY)$/;

function quoteTomlString(value: string): string {
	return JSON.stringify(value);
}

function inferClass(
	key: string,
	inRequiredSecrets: boolean,
	inSecretsManifest: boolean,
): EnvKeyClass {
	const standard = STANDARD_ENV_KEYS.get(key);
	if (standard) return standard;
	if (inRequiredSecrets || inSecretsManifest || SECRET_NAME_HINT.test(key)) {
		return "secret";
	}
	return "runtime-env";
}

/**
 * Drafts a `config/env.toml` document from legacy `config/env-manifest.txt`,
 * `config/required-secrets.txt`, and any detected secrets manifest (`infra/secrets.toml`
 * or `effigy.toml`).
 */
export async function migrateEnvAuthority(rootPath: string): Promise<string> {
	const root = path.resolve(rootPath);
	const manifestContent = await readTextFile(path.join(root, ENV_MANIFEST_RELATIVE));
	const requiredContent = await readTextFile(path.join(root, REQUIRED_SECRETS_RELATIVE));

	const manifestKeys = manifestContent ? parseKeyFile(manifestContent).keys : [];
	const requiredKeys = new Set(requiredContent ? parseKeyFile(requiredContent).keys : []);

	const { paths: secretPaths } = await resolveSecretsManifestPaths(root);
	const secretEntries = await parseSecretsManifestFiles(root, secretPaths, false);
	const blueprintPaths = await resolveBlueprintPaths(root);

	const allKeys = new Set<string>([...manifestKeys, ...requiredKeys, ...secretEntries.keys()]);
	const sortedKeys = [...allKeys].sort((a, b) => a.localeCompare(b));

	const lines: string[] = [
		"# Drafted by `underlay-env-authority migrate`. Review consumers, required",
		"# levels, and descriptions before removing legacy .txt files.",
		"version = 1",
		"",
	];

	if (secretPaths.length > 0 || blueprintPaths.length > 0) {
		lines.push("[scan]");
		if (secretPaths.length === 1 && secretPaths[0]) {
			lines.push(`secrets = ${quoteTomlString(secretPaths[0])}`);
		} else if (secretPaths.length > 1) {
			lines.push(`secrets = [${secretPaths.map(quoteTomlString).join(", ")}]`);
		}
		if (blueprintPaths.length > 0) {
			lines.push(`blueprints = [${blueprintPaths.map(quoteTomlString).join(", ")}]`);
		}
		lines.push("");
	}

	for (const key of sortedKeys) {
		const secretEntry = secretEntries.get(key);
		const inRequired = requiredKeys.has(key);
		const keyClass = inferClass(key, inRequired, secretEntry !== undefined);

		lines.push(`[keys.${key}]`);
		lines.push(`class = ${quoteTomlString(keyClass)}`);

		if (inRequired || secretEntry?.required === true) {
			lines.push(`required = "always"`);
		}

		if (keyClass === "secret" && secretEntry && secretEntry.targets.length > 0) {
			lines.push(`vault_targets = [${secretEntry.targets.map(quoteTomlString).join(", ")}]`);
		}

		if (secretEntry?.description) {
			lines.push(`description = ${quoteTomlString(secretEntry.description)}`);
		}

		lines.push("");
	}

	return lines.join("\n");
}
