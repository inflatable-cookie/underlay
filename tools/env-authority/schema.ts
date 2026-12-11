import { parse as parseToml } from "smol-toml";
import {
	ENV_AUTHORITY_RULE_IDS,
	ENV_TOML_RELATIVE,
	isPlainObject,
	isStringArray,
	KEY_PATTERN,
	pushViolation,
	STANDARD_ENV_KEYS,
	type EnvAuthorityViolation,
	type EnvKeyClass,
	type EnvKeyDeclaration,
	type EnvKeyRequired,
	type EnvTomlScanConfig,
	type ParsedEnvToml,
} from "./types.js";

const VALID_CLASSES = new Set<EnvKeyClass>(["secret", "runtime-env", "tooling"]);
const VALID_REQUIRED = new Set<EnvKeyRequired>(["always", "deployed", "conditional"]);
const ALLOWED_TOP_LEVEL = new Set(["version", "scan", "blueprint_services", "keys"]);
const ALLOWED_SCAN_FIELDS = new Set(["sources", "secrets", "blueprints"]);
const ALLOWED_KEY_FIELDS = new Set([
	"class",
	"required",
	"when",
	"consumers",
	"vault_targets",
	"aliases",
	"description",
]);

export function parseEnvToml(
	content: string,
	violations: EnvAuthorityViolation[],
): ParsedEnvToml | undefined {
	let raw: unknown;
	try {
		raw = parseToml(content);
	} catch (error) {
		const message = error instanceof Error ? error.message : "invalid TOML syntax";
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
			ENV_TOML_RELATIVE,
			`failed to parse TOML: ${message}`,
		);
		return undefined;
	}

	if (!isPlainObject(raw)) {
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
			ENV_TOML_RELATIVE,
			"root document must be a TOML table",
		);
		return undefined;
	}

	for (const key of Object.keys(raw)) {
		if (!ALLOWED_TOP_LEVEL.has(key)) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
				ENV_TOML_RELATIVE,
				`unknown top-level key "${key}"`,
			);
		}
	}

	if (raw.version !== 1) {
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
			ENV_TOML_RELATIVE,
			"version must be 1",
		);
	}

	const scan: EnvTomlScanConfig = {};
	if (raw.scan !== undefined) {
		if (!isPlainObject(raw.scan)) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
				ENV_TOML_RELATIVE,
				"[scan] must be a table",
			);
		} else {
			for (const field of Object.keys(raw.scan)) {
				if (!ALLOWED_SCAN_FIELDS.has(field)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`unknown [scan] key "${field}"`,
					);
				}
			}

			if (raw.scan.sources !== undefined) {
				if (!isStringArray(raw.scan.sources)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						"scan.sources must be an array of strings",
					);
				} else {
					scan.sources = raw.scan.sources;
				}
			}

			if (raw.scan.secrets !== undefined) {
				if (typeof raw.scan.secrets === "string" || isStringArray(raw.scan.secrets)) {
					scan.secrets = raw.scan.secrets;
				} else {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						"scan.secrets must be a string or array of strings",
					);
				}
			}

			if (raw.scan.blueprints !== undefined) {
				if (!isStringArray(raw.scan.blueprints)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						"scan.blueprints must be an array of strings",
					);
				} else {
					scan.blueprints = raw.scan.blueprints;
				}
			}
		}
	}

	const blueprintServices: Record<string, string[]> = {};
	if (raw.blueprint_services !== undefined) {
		if (!isPlainObject(raw.blueprint_services)) {
			pushViolation(
				violations,
				ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
				ENV_TOML_RELATIVE,
				"[blueprint_services] must be a table",
			);
		} else {
			for (const [serviceName, target] of Object.entries(raw.blueprint_services)) {
				if (typeof target === "string" && target.trim().length > 0) {
					blueprintServices[serviceName] = [target.trim()];
				} else if (isStringArray(target) && target.every((item) => item.trim().length > 0)) {
					blueprintServices[serviceName] = target.map((item) => item.trim());
				} else {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`blueprint_services.${serviceName} must be a non-empty consumer name or array of consumer names`,
					);
				}
			}
		}
	}

	const keys = new Map<string, EnvKeyDeclaration>();
	const aliasToCanonical = new Map<string, string>();

	if (raw.keys === undefined) {
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
			ENV_TOML_RELATIVE,
			"missing [keys] table",
		);
	} else if (!isPlainObject(raw.keys)) {
		pushViolation(
			violations,
			ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
			ENV_TOML_RELATIVE,
			"[keys] must be a table",
		);
	} else {
		for (const [keyName, entry] of Object.entries(raw.keys)) {
			if (!KEY_PATTERN.test(keyName)) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
					ENV_TOML_RELATIVE,
					`key "${keyName}" is not a valid environment variable name`,
				);
				continue;
			}

			if (!isPlainObject(entry)) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
					ENV_TOML_RELATIVE,
					`[keys.${keyName}] must be a table`,
				);
				continue;
			}

			for (const field of Object.keys(entry)) {
				if (!ALLOWED_KEY_FIELDS.has(field)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}] has unknown field "${field}"`,
					);
				}
			}

			const rawClass = entry.class;
			let keyClass: EnvKeyClass = "runtime-env";
			if (typeof rawClass !== "string" || !VALID_CLASSES.has(rawClass as EnvKeyClass)) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
					ENV_TOML_RELATIVE,
					`[keys.${keyName}].class must be "secret", "runtime-env", or "tooling"`,
				);
			} else {
				keyClass = rawClass as EnvKeyClass;
			}

			const expectedStandardClass = STANDARD_ENV_KEYS.get(keyName);
			if (expectedStandardClass && keyClass !== expectedStandardClass) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.STANDARD_KEY_CLASS_MISMATCH,
					ENV_TOML_RELATIVE,
					`standard key ${keyName} must have class "${expectedStandardClass}" (got "${keyClass}")`,
				);
			}

			let required: EnvKeyRequired | undefined;
			if (entry.required !== undefined) {
				if (
					typeof entry.required !== "string" ||
					!VALID_REQUIRED.has(entry.required as EnvKeyRequired)
				) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}].required must be "always", "deployed", or "conditional"`,
					);
				} else {
					required = entry.required as EnvKeyRequired;
				}
			}

			let when: string | undefined;
			if (entry.when !== undefined) {
				if (typeof entry.when !== "string" || entry.when.trim().length === 0) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}].when must be a non-empty string`,
					);
				} else {
					when = entry.when.trim();
				}
			}

			if (required === "conditional" && !when) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
					ENV_TOML_RELATIVE,
					`[keys.${keyName}] has required = "conditional" without a "when" condition`,
				);
			}

			let consumers: string[] = [];
			if (entry.consumers !== undefined) {
				if (
					!isStringArray(entry.consumers) ||
					entry.consumers.some((item) => item.trim().length === 0)
				) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}].consumers must be an array of non-empty strings`,
					);
				} else {
					consumers = entry.consumers.map((item) => item.trim());
				}
			}

			if ((required === "always" || required === "deployed") && consumers.length === 0) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.REQUIRED_KEY_NO_CONSUMERS,
					ENV_TOML_RELATIVE,
					`[keys.${keyName}] is required = "${required}" without consumers; --live --consumer and blueprint service checks will skip it`,
					"warning",
				);
			}

			let vaultTargets: string[] = [];
			if (entry.vault_targets !== undefined) {
				if (
					!isStringArray(entry.vault_targets) ||
					entry.vault_targets.some((item) => item.trim().length === 0)
				) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}].vault_targets must be an array of non-empty strings`,
					);
				} else if (keyClass !== "secret" && entry.vault_targets.length > 0) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}].vault_targets is only allowed for class = "secret"`,
					);
				} else {
					vaultTargets = entry.vault_targets.map((item) => item.trim());
				}
			}

			let aliases: string[] = [];
			if (entry.aliases !== undefined) {
				if (!isStringArray(entry.aliases)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}].aliases must be an array of environment variable names`,
					);
				} else {
					for (const alias of entry.aliases) {
						if (!KEY_PATTERN.test(alias)) {
							pushViolation(
								violations,
								ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
								ENV_TOML_RELATIVE,
								`[keys.${keyName}].aliases contains invalid key "${alias}"`,
							);
							continue;
						}
						if (alias === keyName) {
							pushViolation(
								violations,
								ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
								ENV_TOML_RELATIVE,
								`[keys.${keyName}].aliases cannot alias itself`,
							);
							continue;
						}
						const existingOwner = aliasToCanonical.get(alias);
						if (existingOwner) {
							pushViolation(
								violations,
								ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
								ENV_TOML_RELATIVE,
								`alias ${alias} is declared on both ${existingOwner} and ${keyName}`,
							);
							continue;
						}
						aliasToCanonical.set(alias, keyName);
						aliases.push(alias);
					}
				}
			}

			let description: string | undefined;
			if (entry.description !== undefined) {
				if (typeof entry.description !== "string") {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
						ENV_TOML_RELATIVE,
						`[keys.${keyName}].description must be a string`,
					);
				} else {
					description = entry.description;
				}
			}

			keys.set(keyName, {
				name: keyName,
				class: keyClass,
				required,
				when,
				consumers,
				vaultTargets,
				aliases,
				description,
			});
		}

		for (const [alias, owner] of aliasToCanonical) {
			if (keys.has(alias)) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.ENV_TOML_INVALID,
					ENV_TOML_RELATIVE,
					`alias ${alias} on ${owner} collides with [keys.${alias}]`,
				);
			}
		}
	}

	return {
		version: typeof raw.version === "number" ? raw.version : 0,
		scan,
		blueprintServices,
		keys,
		aliasToCanonical,
	};
}
