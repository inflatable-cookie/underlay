import { randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { environmentFrom, loadConfig, type LoadConfigOptions } from "./load-config.js";
import { parseWebUrl, profileOrigin } from "./profile.js";
import { isSet, SHARED_SECRET_PATHS } from "./schema.js";
import { isUnsafeKey, readDottedValue, type ConfigValue } from "./tables.js";

const urlFields = {
	baseUrl: "app.urls.api_base_url",
	apiVersion: "app.urls.api_version",
	frontUrl: "app.urls.front_url",
	adminUrl: "app.urls.admin_url",
};

const errorTrackingFields = {
	errorTrackingAdapter: "observability.error_tracking.adapter",
	errorTrackingIngest: "observability.error_tracking.public_ingest",
	errorTrackingConnectOrigin: "observability.error_tracking.connect_origin",
	errorTrackingPublicAuth: "observability.error_tracking.public_auth",
	release: "observability.error_tracking.release",
};

export interface PublicConfigField {
	key: string;
	optional?: boolean;
}

export interface GeneratePublicConfigOptions extends LoadConfigOptions {
	/** Generated TypeScript file, relative to projectRoot unless absolute. */
	output: string;
	fields?: Readonly<Record<string, PublicConfigField>>;
	include?: readonly "errorTracking"[];
}

type PublicScalar = string | boolean | number;
type PublicValue = PublicScalar | readonly PublicScalar[] | null;

function isPublicScalar(value: ConfigValue): value is PublicScalar {
	return (
		typeof value === "string" ||
		typeof value === "boolean" ||
		(typeof value === "number" && Number.isFinite(value))
	);
}

/** Write a browser-safe module exporting `publicApiConfig`. Return the generated values. */
export function generatePublicConfig(
	options: GeneratePublicConfigOptions,
): Readonly<Record<string, PublicValue>> {
	const fields = new Map<string, PublicConfigField>();
	for (const [name, key] of Object.entries(urlFields)) fields.set(name, { key, optional: true });
	if (options.include?.includes("errorTracking")) {
		for (const [name, key] of Object.entries(errorTrackingFields))
			fields.set(name, { key, optional: true });
	}
	for (const [name, field] of Object.entries(options.fields ?? {})) {
		if (!name.trim() || isUnsafeKey(name) || name === "environment" || fields.has(name)) {
			throw new Error(`Public config field name is reserved or invalid: ${name}`);
		}
		fields.set(name, field);
	}

	const blocked = [...SHARED_SECRET_PATHS, ...(options.secretPaths ?? [])];
	for (const { key } of fields.values()) {
		if (!key.trim() || key.split(".").some((part) => !part.trim() || isUnsafeKey(part))) {
			throw new Error(`Invalid public config path: ${key}`);
		}
		if (
			blocked.some(
				(secret) => key === secret || key.startsWith(secret + ".") || secret.startsWith(key + "."),
			)
		) {
			throw new Error(`Secret config path cannot be made public: ${key}`);
		}
	}

	const { config, envName } = loadConfig(options);
	const values: Record<string, PublicValue> = { environment: envName };
	for (const [name, { key, optional }] of fields) {
		const value = readDottedValue(config, key);
		if (!isSet(value)) {
			if (!optional) throw new Error(`Missing public config value: ${key}`);
			values[name] = null;
		} else if (value !== undefined && isPublicScalar(value)) {
			values[name] = value;
		} else if (Array.isArray(value) && value.every(isPublicScalar)) {
			values[name] = value;
		} else {
			throw new Error(`Public config value must be a scalar or list of scalars: ${key}`);
		}
	}

	const output = resolve(options.projectRoot ?? process.cwd(), options.output);
	const contents = `export const publicApiConfig = ${JSON.stringify(values, null, 2)} as const;\n`;
	writeIfChanged(output, contents);
	return values;
}

function writeIfChanged(output: string, contents: string): void {
	try {
		if (readFileSync(output, "utf8") === contents) return;
	} catch (cause) {
		if (!(cause instanceof Error && "code" in cause && cause.code === "ENOENT")) throw cause;
	}
	mkdirSync(dirname(output), { recursive: true });
	const temporary = `${output}.${randomUUID()}.tmp`;
	try {
		writeFileSync(temporary, contents, { flag: "wx" });
		renameSync(temporary, output);
	} finally {
		rmSync(temporary, { force: true });
	}
}

export interface ResolveServerApiBaseUrlOptions {
	env: NodeJS.ProcessEnv;
	urlKey: string;
	hostPortKey: string;
	allowProfile: boolean;
	/** The caller decides when to supply this development fallback. */
	devFallback?: string;
}

/** Resolve the server's API target from runtime settings without reading TOML. */
export function resolveServerApiBaseUrl({
	env,
	urlKey,
	hostPortKey,
	allowProfile,
	devFallback,
}: ResolveServerApiBaseUrlOptions): string {
	const explicit = env[urlKey]?.trim();
	if (explicit) return serverUrl(explicit, urlKey);

	const profile =
		allowProfile && environmentFrom(env)?.toLowerCase() === "effigy"
			? env.EFFIGY_PROFILE_API_PUBLIC_URL?.trim()
			: undefined;
	if (profile) {
		const origin = profileOrigin(profile);
		if (!origin) throw new Error("EFFIGY_PROFILE_API_PUBLIC_URL must be an https origin");
		return origin;
	}

	const hostPort = env[hostPortKey]?.trim();
	if (hostPort) {
		if (!/^(?:\[[\da-f:.]+\]|[\da-z_.-]+):\d+$/i.test(hostPort)) {
			throw new Error(`${hostPortKey} must be a host:port pair`);
		}
		return serverUrl(`http://${hostPort}`, hostPortKey);
	}
	const fallback = devFallback?.trim();
	if (fallback) return serverUrl(fallback, "devFallback");
	throw new Error(`Set ${urlKey} or ${hostPortKey} for the server API target`);
}

function serverUrl(value: string, subject: string): string {
	if (!parseWebUrl(value)) throw new Error(`${subject} must be an absolute http(s) URL`);
	return value;
}
