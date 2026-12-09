import path from "node:path";
import { parseRenderBlueprint, resolveBlueprintPaths } from "./blueprints.js";
import { parseKeyFile } from "./legacy.js";
import { parseEnvToml } from "./schema.js";
import {
	parseSecretsManifestFiles,
	resolveSecretsManifestPaths,
	type SecretsManifestEntry,
} from "./secrets-manifest.js";
import { findSourceKeyFiles } from "./source-scan.js";
import {
	BRIDGED_ENV_ALIASES,
	ENV_MANIFEST_RELATIVE,
	ENV_TOML_RELATIVE,
	readTextFile,
	REQUIRED_SECRETS_RELATIVE,
	STANDARD_ENV_KEYS,
	type EnvAuthorityViolation,
	type EnvKeyClass,
} from "./types.js";

const SECRET_NAME_HINT =
	/(?:_SECRET|_PASSWORD|_TOKEN|_PRIVATE_KEY|_API_KEY|_DSN|_MAC|_ENCRYPTION_KEY)$/;

/**
 * Shared keys that are required only when the corresponding service or feature
 * is enabled (Contract 031), with a placeholder `when` description.
 */
const SHARED_CONDITIONAL_KEYS: ReadonlyMap<string, string> = new Map([
	["DATABASE_URL", "TODO: when deployed with Service::Postgres"],
	["AUTH_JWT_PRIVATE_KEY", "TODO: when deployed with Service::Auth"],
	["AUTH_JWT_PUBLIC_KEY", "TODO: when deployed with Service::Auth"],
	["ENCRYPTION_KEY", "TODO: when deployed with Service::Auth"],
	["AUTH_OAUTH_SECRET_KEY", "TODO: when OAuth token encryption is enabled"],
	["AUTH_GOOGLE_CLIENT_ID", "TODO: when Google OAuth is enabled"],
	["AUTH_GOOGLE_CLIENT_SECRET", "TODO: when Google OAuth is enabled"],
	["AUTH_GOOGLE_REDIRECT_URI", "TODO: when Google OAuth is enabled"],
	["SMTP_HOST", "TODO: when deployed with Service::Email (smtp adapter)"],
	["SMTP_PORT", "TODO: when deployed with Service::Email (smtp adapter)"],
	["SMTP_USERNAME", "TODO: when SMTP authentication is enabled"],
	["SMTP_PASSWORD", "TODO: when SMTP authentication is enabled"],
	["BLOB_S3_BUCKET", "TODO: when deployed with Service::S3"],
	["AWS_ACCESS_KEY_ID", "TODO: when static AWS credentials are used"],
	["AWS_SECRET_ACCESS_KEY", "TODO: when static AWS credentials are used"],
	["AWS_SESSION_TOKEN", "TODO: when temporary AWS credentials are used"],
	["ERROR_TRACKING_DSN", "TODO: when error tracking is enabled"],
	["ERROR_TRACKING_AUTH", "TODO: when error tracking auth is enabled"],
]);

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
 * If `key` is a known built-in bridged alias (e.g. `ENVIRONMENT_NAME`) or an
 * app-prefixed legacy alias of a shared key (e.g. `ACME_ENV` -> `ENVIRONMENT`,
 * `ACME_DATABASE_URL` -> `DATABASE_URL`), returns the canonical key name.
 */
function resolveCanonicalKey(key: string): string | undefined {
	const builtIn = BRIDGED_ENV_ALIASES.get(key);
	if (builtIn) return builtIn;
	if (STANDARD_ENV_KEYS.has(key)) return undefined;

	const envSuffix = /^[A-Z][A-Z0-9]*_(?:ENV|ENVIRONMENT)$/.exec(key);
	if (envSuffix) return "ENVIRONMENT";

	const underscoreIndex = key.indexOf("_");
	if (underscoreIndex > 0) {
		const suffix = key.slice(underscoreIndex + 1);
		if (STANDARD_ENV_KEYS.has(suffix) && !BRIDGED_ENV_ALIASES.has(suffix)) {
			return suffix;
		}
	}
	return undefined;
}

function consumerFromSourcePath(relativePath: string): string | undefined {
	const parts = relativePath.split("/").filter(Boolean);
	if (parts.length < 2) return undefined;
	const [first, second] = parts;
	if (!first) return undefined;
	if (
		(first === "crates" || first === "apps" || first === "packages" || first === "services") &&
		second
	) {
		return second;
	}
	return first;
}

interface DraftKeyEntry {
	aliases: Set<string>;
	inRequired: boolean;
	secretEntry?: SecretsManifestEntry;
	consumers: Set<string>;
}

function getOrCreateDraft(map: Map<string, DraftKeyEntry>, key: string): DraftKeyEntry {
	let entry = map.get(key);
	if (!entry) {
		entry = {
			aliases: new Set(),
			inRequired: false,
			consumers: new Set(),
		};
		map.set(key, entry);
	}
	return entry;
}

/**
 * Drafts a `config/env.toml` document from legacy `config/env-manifest.txt`,
 * `config/required-secrets.txt`, any detected secrets manifest (`infra/secrets.toml`
 * or `effigy.toml`), blueprints, and scanned source locations.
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

	// Reuse any existing [blueprint_services] mapping if config/env.toml already exists.
	const existingBlueprintServices: Record<string, string[]> = {};
	const existingEnvToml = await readTextFile(path.join(root, ENV_TOML_RELATIVE));
	if (existingEnvToml) {
		const ignoredViolations: EnvAuthorityViolation[] = [];
		const parsedExisting = parseEnvToml(existingEnvToml, ignoredViolations);
		if (parsedExisting) {
			for (const [serviceName, consumers] of Object.entries(parsedExisting.blueprintServices)) {
				existingBlueprintServices[serviceName] = [...consumers];
			}
		}
	}

	const allRawKeys = new Set<string>([...manifestKeys, ...requiredKeys, ...secretEntries.keys()]);
	const drafts = new Map<string, DraftKeyEntry>();
	const aliasToCanonical = new Map<string, string>();

	for (const rawKey of allRawKeys) {
		const canonical = resolveCanonicalKey(rawKey);
		const targetKey = canonical ?? rawKey;
		const draft = getOrCreateDraft(drafts, targetKey);
		if (canonical) {
			draft.aliases.add(rawKey);
			aliasToCanonical.set(rawKey, canonical);
		}
		if (requiredKeys.has(rawKey)) {
			draft.inRequired = true;
		}
		const secretEntry = secretEntries.get(rawKey);
		if (secretEntry && (!draft.secretEntry || targetKey === rawKey)) {
			draft.secretEntry = secretEntry;
		}
	}

	// Collect consumers from blueprints (and draft [blueprint_services] if not already mapped).
	const draftedBlueprintServices = new Map<string, string[]>();
	for (const [serviceName, consumers] of Object.entries(existingBlueprintServices)) {
		draftedBlueprintServices.set(serviceName, consumers);
	}
	const allBlueprintConsumers = new Set<string>();
	for (const relativePath of blueprintPaths) {
		const content = await readTextFile(path.join(root, relativePath));
		if (!content) continue;
		const services = parseRenderBlueprint(content);
		for (const service of services) {
			if (!service.name) continue;
			const mapped = draftedBlueprintServices.get(service.name) ?? [service.name];
			draftedBlueprintServices.set(service.name, mapped);
			for (const consumer of mapped) allBlueprintConsumers.add(consumer);

			for (const envVar of service.envVars) {
				if (!envVar.key) continue;
				const canonical =
					aliasToCanonical.get(envVar.key) ?? resolveCanonicalKey(envVar.key) ?? envVar.key;
				const draft = drafts.get(canonical);
				if (!draft) continue;
				for (const consumer of mapped) {
					draft.consumers.add(consumer);
				}
			}
		}
	}

	// Collect consumers from source locations.
	const sourceKeyFiles = await findSourceKeyFiles(root);
	for (const [keyName, files] of sourceKeyFiles) {
		const canonical = aliasToCanonical.get(keyName) ?? resolveCanonicalKey(keyName) ?? keyName;
		const draft = drafts.get(canonical);
		if (!draft) continue;
		for (const relativePath of files) {
			const consumer = consumerFromSourcePath(relativePath);
			if (consumer) draft.consumers.add(consumer);
		}
	}

	const sortedKeys = [...drafts.keys()].sort((a, b) => a.localeCompare(b));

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

	if (draftedBlueprintServices.size > 0) {
		lines.push("[blueprint_services]");
		for (const serviceName of [...draftedBlueprintServices.keys()].sort((a, b) =>
			a.localeCompare(b),
		)) {
			const consumers = draftedBlueprintServices.get(serviceName) ?? [];
			lines.push(
				`${quoteTomlString(serviceName)} = [${consumers.map(quoteTomlString).join(", ")}]`,
			);
		}
		lines.push("");
	}

	for (const key of sortedKeys) {
		const draft = drafts.get(key);
		if (!draft) continue;
		const secretEntry = draft.secretEntry;
		const keyClass = inferClass(key, draft.inRequired, secretEntry !== undefined);
		const consumers = [...draft.consumers].sort((a, b) => a.localeCompare(b));
		const aliases = [...draft.aliases].sort((a, b) => a.localeCompare(b));

		lines.push(`[keys.${key}]`);
		lines.push(`class = ${quoteTomlString(keyClass)}`);

		if (draft.inRequired || secretEntry?.required === true) {
			const sharedCondition = SHARED_CONDITIONAL_KEYS.get(key);
			const onlySubsetOfBlueprintConsumers =
				allBlueprintConsumers.size > 1 &&
				consumers.length > 0 &&
				consumers.length < allBlueprintConsumers.size;
			if (sharedCondition) {
				lines.push(`required = "conditional"`);
				lines.push(`when = ${quoteTomlString(sharedCondition)}`);
			} else if (onlySubsetOfBlueprintConsumers) {
				lines.push(`required = "conditional"`);
				lines.push(`when = "TODO: describe when this key is required"`);
			} else {
				lines.push(`required = "always"`);
			}
		}

		if (consumers.length > 0) {
			lines.push(`consumers = [${consumers.map(quoteTomlString).join(", ")}]`);
		} else {
			lines.push(`# TODO: set consumers = [...]`);
		}

		if (aliases.length > 0) {
			lines.push(`aliases = [${aliases.map(quoteTomlString).join(", ")}]`);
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
