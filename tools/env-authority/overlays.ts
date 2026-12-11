import { readdir } from "node:fs/promises";
import path from "node:path";
import { parse as parseToml } from "smol-toml";
import { FILE_SECRET_PATHS, SHARED_SECRET_PATHS } from "../../schema.js";
import {
	ENV_AUTHORITY_RULE_IDS,
	isPlainObject,
	pushViolation,
	readTextFile,
	type EnvAuthorityViolation,
} from "./types.js";

/**
 * Shared fields forbidden in `config/default.toml` by Contract 031
 * ("URLs, hostnames, cookie domain, passkey RP ID or origins, adapter choice,
 * endpoints or credentials").
 */
const NON_NEUTRAL_DEFAULT_PATHS = new Set([
	"app.environment",
	"app.urls.api_base_url",
	"app.urls.front_url",
	"app.urls.admin_url",
	"web.cors.allowed_origins",
	"web.cookies.domain",
	"services.email.adapter",
	"services.email.app_url",
	"services.email.smtp_host",
	"services.s3.bucket",
	"services.s3.endpoint_url",
	"services.s3.public_base_url",
	"services.s3.presign_url_base",
	"services.s3.allow_noop",
	"auth.webauthn_rp_id",
	"auth.webauthn_rp_origin",
	"auth.webauthn_rp_origins",
	"auth.webauthn_additional_rp_origins",
	"auth.google_redirect_uri",
	"observability.error_tracking.adapter",
	"observability.error_tracking.public_ingest",
	"observability.error_tracking.connect_origin",
]);

const URL_VALUE_PATTERN = /^https?:\/\//i;
const CREDENTIAL_KEY_PATTERN =
	/(?:^|_)(?:password|secret|api_key|private_key|access_key|access_key_id|secret_access_key|session_token|token|dsn|credential|credentials)$/;
const ADAPTER_OR_ENDPOINT_KEY_PATTERN = /(?:^|_)(?:adapter|endpoint|endpoint_url|base_url)$/;

const FILE_SECRET_SET = new Set(FILE_SECRET_PATHS);
const SHARED_SECRET_SET = new Set(SHARED_SECRET_PATHS);
const LOCAL_DEV_OVERLAYS = new Set(["effigy.toml", "local.toml", "test.toml"]);

function isNonEmptyValue(value: unknown): boolean {
	if (value === undefined || value === null) return false;
	if (typeof value === "string") return value.trim().length > 0;
	if (Array.isArray(value)) return value.length > 0;
	if (typeof value === "boolean") return value === true;
	return true;
}

function walkTomlLeaves(
	table: Record<string, unknown>,
	visitor: (dottedPath: string, leafKey: string, value: unknown) => void,
	prefix = "",
): void {
	for (const [key, value] of Object.entries(table)) {
		const dottedPath = prefix ? `${prefix}.${key}` : key;
		if (isPlainObject(value)) {
			walkTomlLeaves(value, visitor, dottedPath);
		} else {
			visitor(dottedPath, key, value);
		}
	}
}

export async function checkConfigOverlays(
	root: string,
	violations: EnvAuthorityViolation[],
): Promise<void> {
	const configDir = path.join(root, "config");
	let entries;
	try {
		entries = await readdir(configDir, { withFileTypes: true });
	} catch {
		return;
	}

	const tomlFiles = entries
		.filter((entry) => entry.isFile() && entry.name.endsWith(".toml"))
		.map((entry) => entry.name)
		.filter((name) => name !== "env.toml")
		.sort((a, b) => a.localeCompare(b));

	for (const fileName of tomlFiles) {
		const relativePath = `config/${fileName}`;
		const content = await readTextFile(path.join(configDir, fileName));
		if (!content) continue;

		let parsed: unknown;
		try {
			parsed = parseToml(content);
		} catch {
			// Broken TOML syntax in overlays is handled by ConfigLoader; skip here.
			continue;
		}
		if (!isPlainObject(parsed)) continue;

		if (fileName === "default.toml") {
			walkTomlLeaves(parsed, (dottedPath, leafKey, value) => {
				if (!isNonEmptyValue(value)) return;

				if (SHARED_SECRET_SET.has(dottedPath)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.OVERLAY_SECRET_VALUE,
						relativePath,
						`secret field ${dottedPath} must not be set in ${relativePath}`,
					);
					return;
				}

				if (NON_NEUTRAL_DEFAULT_PATHS.has(dottedPath)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.DEFAULT_CONFIG_NOT_NEUTRAL,
						relativePath,
						`${dottedPath} is environment-specific and must not be set in ${relativePath}`,
					);
					return;
				}

				if (typeof value === "string" && URL_VALUE_PATTERN.test(value.trim())) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.DEFAULT_CONFIG_NOT_NEUTRAL,
						relativePath,
						`${dottedPath} contains a URL; move environment URLs out of ${relativePath}`,
					);
					return;
				}

				if (
					Array.isArray(value) &&
					value.some((item) => typeof item === "string" && URL_VALUE_PATTERN.test(item.trim()))
				) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.DEFAULT_CONFIG_NOT_NEUTRAL,
						relativePath,
						`${dottedPath} contains a URL; move environment URLs out of ${relativePath}`,
					);
					return;
				}

				if (CREDENTIAL_KEY_PATTERN.test(leafKey)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.DEFAULT_CONFIG_NOT_NEUTRAL,
						relativePath,
						`${dottedPath} looks like a credential and must not be set in ${relativePath}`,
					);
					return;
				}

				if (typeof value === "string" && ADAPTER_OR_ENDPOINT_KEY_PATTERN.test(leafKey)) {
					pushViolation(
						violations,
						ENV_AUTHORITY_RULE_IDS.DEFAULT_CONFIG_NOT_NEUTRAL,
						relativePath,
						`${dottedPath} sets an adapter or endpoint and must not be set in ${relativePath}`,
					);
				}
			});
			continue;
		}

		// Non-default overlays: enforce no secret fields in any overlay.
		// Per Contract 031, effigy.toml / local.toml / test.toml may hold the four
		// local-dev file secret fields (postgres url/test_url and s3 access/secret key),
		// while deployed overlays forbid all shared secret fields and all overlays
		// forbid never-in-file secrets.
		const isLocalDevOverlay = LOCAL_DEV_OVERLAYS.has(fileName);
		walkTomlLeaves(parsed, (dottedPath, leafKey, value) => {
			if (!isNonEmptyValue(value)) return;

			if (SHARED_SECRET_SET.has(dottedPath)) {
				if (isLocalDevOverlay && FILE_SECRET_SET.has(dottedPath)) {
					return;
				}
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.OVERLAY_SECRET_VALUE,
					relativePath,
					`secret field ${dottedPath} must not be set in ${relativePath}`,
				);
				return;
			}

			if (!isLocalDevOverlay && CREDENTIAL_KEY_PATTERN.test(leafKey)) {
				pushViolation(
					violations,
					ENV_AUTHORITY_RULE_IDS.OVERLAY_SECRET_VALUE,
					relativePath,
					`secret-like field ${dottedPath} must not be set in deployed overlay ${relativePath}`,
				);
			}
		});
	}
}
