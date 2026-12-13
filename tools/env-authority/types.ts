import { readFileSync } from "node:fs";
import { readFile, stat } from "node:fs/promises";

export const ENV_AUTHORITY_RULE_IDS = {
	// Legacy .txt mode
	ENV_MANIFEST_MISSING: "env-manifest-missing",
	REQUIRED_SECRETS_MISSING: "required-secrets-missing",
	ENV_MANIFEST_INVALID: "env-manifest-invalid",
	REQUIRED_SECRETS_INVALID: "required-secrets-invalid",
	REQUIRED_SECRET_UNDECLARED: "required-secret-undeclared",
	// Migration
	LEGACY_MANIFEST_DEPRECATED: "legacy-manifest-deprecated",
	AUTHORITY_CONFLICT: "authority-conflict",
	ENV_AUTHORITY_MISSING: "env-authority-missing",
	// Rule 1: schema & standard-key class
	ENV_TOML_INVALID: "env-toml-invalid",
	STANDARD_KEY_CLASS_MISMATCH: "standard-key-class-mismatch",
	REQUIRED_KEY_NO_CONSUMERS: "required-key-no-consumers",
	// Rule 2: source reads
	UNDECLARED_SOURCE_READ: "undeclared-source-read",
	DYNAMIC_ENV_READ_UNANNOTATED: "dynamic-env-read-unannotated",
	// Rule 3: declared but never read
	DECLARED_KEY_UNUSED: "declared-key-unused",
	// Rule 4: secrets manifest agreement
	SECRETS_MANIFEST_MISSING: "secrets-manifest-missing",
	SECRETS_MANIFEST_INVALID: "secrets-manifest-invalid",
	SECRETS_MANIFEST_UNDECLARED: "secrets-manifest-undeclared",
	SECRETS_MANIFEST_MISSING_KEY: "secrets-manifest-missing-key",
	SECRETS_MANIFEST_TARGET_MISMATCH: "secrets-manifest-target-mismatch",
	// Rule 5: blueprints
	BLUEPRINT_KEY_UNDECLARED: "blueprint-key-undeclared",
	BLUEPRINT_SECRET_PLAINTEXT: "blueprint-secret-plaintext",
	BLUEPRINT_REQUIRED_KEY_MISSING: "blueprint-required-key-missing",
	// Rule 6: environment-neutral default.toml & overlay secrets
	DEFAULT_CONFIG_NOT_NEUTRAL: "default-config-not-neutral",
	OVERLAY_SECRET_VALUE: "overlay-secret-value",
	// Live check (--live)
	LIVE_REQUIRED_KEY_MISSING: "live-required-key-missing",
} as const;

export type EnvAuthorityRuleId =
	(typeof ENV_AUTHORITY_RULE_IDS)[keyof typeof ENV_AUTHORITY_RULE_IDS];

export type EnvAuthoritySeverity = "error" | "warning";

export interface EnvAuthorityViolation {
	ruleId: EnvAuthorityRuleId;
	severity: EnvAuthoritySeverity;
	path: string;
	detail: string;
}

export type EnvKeyClass = "secret" | "runtime-env" | "tooling";
export type EnvKeyRequired = "always" | "deployed" | "conditional";

export interface EnvKeyDeclaration {
	name: string;
	class: EnvKeyClass;
	required?: EnvKeyRequired;
	when?: string;
	consumers: string[];
	vaultTargets: string[];
	aliases: string[];
	description?: string;
}

export interface EnvTomlScanConfig {
	sources?: string[];
	secrets?: string | string[];
	blueprints?: string[];
}

export interface ParsedEnvToml {
	version: number;
	scan: EnvTomlScanConfig;
	blueprintServices: Record<string, string[]>;
	keys: Map<string, EnvKeyDeclaration>;
	/** Maps every alias -> canonical key name. */
	aliasToCanonical: Map<string, string>;
}

export const ENV_TOML_RELATIVE = "config/env.toml";
export const ENV_MANIFEST_RELATIVE = "config/env-manifest.txt";
export const REQUIRED_SECRETS_RELATIVE = "config/required-secrets.txt";
export const KEY_PATTERN = /^[A-Za-z_][A-Za-z0-9_]*$/;

interface StandardEnvKeysFixture {
	keys: Record<string, "secret" | "runtime-env">;
	bridgedAliases: Record<string, string>;
}

const standardKeysFixture = JSON.parse(
	readFileSync(new URL("../../standard-env-keys.json", import.meta.url), "utf8"),
) as StandardEnvKeysFixture;

export const STANDARD_ENV_KEYS: ReadonlyMap<string, "secret" | "runtime-env"> = new Map(
	Object.entries(standardKeysFixture.keys),
);

export const BRIDGED_ENV_ALIASES: ReadonlyMap<string, string> = new Map(
	Object.entries(standardKeysFixture.bridgedAliases),
);

export function pushViolation(
	violations: EnvAuthorityViolation[],
	ruleId: EnvAuthorityRuleId,
	filePath: string,
	detail: string,
	severity: EnvAuthoritySeverity = "error",
): void {
	violations.push({ ruleId, severity, path: filePath, detail });
}

export function sortViolations(violations: EnvAuthorityViolation[]): EnvAuthorityViolation[] {
	return [...violations].sort((a, b) => {
		if (a.severity !== b.severity) return a.severity === "error" ? -1 : 1;
		if (a.ruleId !== b.ruleId) return a.ruleId.localeCompare(b.ruleId);
		if (a.path !== b.path) return a.path.localeCompare(b.path);
		return a.detail.localeCompare(b.detail);
	});
}

export async function pathExists(target: string): Promise<boolean> {
	try {
		await stat(target);
		return true;
	} catch {
		return false;
	}
}

export async function readTextFile(target: string): Promise<string | undefined> {
	try {
		return await readFile(target, "utf8");
	} catch {
		return undefined;
	}
}

export function isPlainObject(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isStringArray(value: unknown): value is string[] {
	return Array.isArray(value) && value.every((item) => typeof item === "string");
}
