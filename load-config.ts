import { existsSync, readFileSync, statSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { parse } from "smol-toml";
import { applyEnvBindings } from "./env-bindings.js";
import { applyProfile, parseWebUrl, validateProfileRoles } from "./profile.js";
import { decodeConfig, FILE_SECRET_PATHS, isSet, type AddIssue } from "./schema.js";
import {
	mergeTables,
	readDottedValue,
	setDottedValue,
	type ConfigTable,
	type ConfigValue,
} from "./tables.js";

export type ConfigEnvironment = "local" | "effigy" | "test" | "dev" | "staging" | "prod";

export type Service = "Postgres" | "Web" | "Auth" | "Email" | "S3";

export interface LoadConfigOptions {
	/** Services whose deployed requirements apply. Defaults to none. */
	require?: readonly Service[];
	projectRoot?: string;
	configDir?: string;
	env?: NodeJS.ProcessEnv;
	/** Override individual environment variables on top of `env` (or `process.env`). */
	envVarOverrides?: Readonly<Record<string, string | undefined>>;
	/** Parsed environment bindings for paths under app-owned namespaces. */
	envOverrides?: Readonly<Record<string, ConfigValue | undefined>>;
	/** App-owned secret paths, which cannot be set in deployed TOML files. */
	secretPaths?: readonly string[];
}

export interface LoadedConfig {
	/** Behavior tier shared with Rust. */
	env: ConfigEnvironment;
	/** Raw overlay name, such as production or uat. */
	envName: string;
	config: ConfigTable;
	warnings: readonly string[];
}

export interface ConfigIssue {
	subject: string;
	message: string;
}

export class ConfigLoadError extends Error {
	constructor(
		readonly issues: readonly ConfigIssue[],
		readonly warnings: readonly string[],
	) {
		super(issues.map(({ subject, message }) => `${subject}: ${message}`).join("\n"));
		this.name = "ConfigLoadError";
	}
}

export function environmentFrom(env: NodeJS.ProcessEnv): string | undefined {
	return env.ENVIRONMENT?.trim() || env.ENVIRONMENT_NAME?.trim() || undefined;
}

function behavior(name: string): ConfigEnvironment {
	switch (name.toLowerCase()) {
		case "local":
			return "local";
		case "effigy":
			return "effigy";
		case "test":
			return "test";
		case "dev":
		case "development":
			return "dev";
		case "staging":
		case "stage":
		case "uat":
			return "staging";
		default:
			return "prod";
	}
}

function findConfigDir(): string {
	const cwd = process.cwd();
	for (let dir = cwd; ; dir = dirname(dir)) {
		const candidate = join(dir, "config");
		if (statSync(join(candidate, "default.toml"), { throwIfNoEntry: false })?.isFile())
			return candidate;
		if (existsSync(join(dir, ".git")) || dirname(dir) === dir) return join(cwd, "config");
	}
}

function readConfigFile(path: string, required: boolean, error: AddIssue): ConfigTable | undefined {
	let raw: string;
	const name = basename(path);
	try {
		raw = readFileSync(path, "utf8");
	} catch (cause) {
		if (cause instanceof Error && "code" in cause && cause.code === "ENOENT") {
			if (required) error(name, "required config file is missing");
		} else {
			error(name, "could not be read");
		}
		return undefined;
	}
	try {
		return parse(raw);
	} catch {
		// The parser includes source lines which may contain credentials.
		error(name, "invalid TOML");
		return undefined;
	}
}

/** Load the canonical TOML stack and apply environment and Effigy overrides. */
export function loadConfig(options: LoadConfigOptions = {}): LoadedConfig {
	const env: NodeJS.ProcessEnv = options.envVarOverrides
		? { ...(options.env ?? process.env), ...options.envVarOverrides }
		: (options.env ?? process.env);
	const warnings: string[] = [];
	const issues: ConfigIssue[] = [];
	const warn = (message: string) => {
		warnings.push(message);
		console.warn(message);
	};
	const error: AddIssue = (subject, message) => issues.push({ subject, message });

	const envName = environmentFrom(env);
	if (!envName) {
		error("ENVIRONMENT", "set it to the name of the config overlay");
		throw new ConfigLoadError(issues, warnings);
	}
	if (!env.ENVIRONMENT?.trim()) warn("ENVIRONMENT_NAME is deprecated; set ENVIRONMENT");
	if ([".", "..", "default"].includes(envName.toLowerCase()) || /[/\\\p{Cc}]/u.test(envName)) {
		error("ENVIRONMENT", "is not a usable overlay file name");
		throw new ConfigLoadError(issues, warnings);
	}

	const tier = behavior(envName);
	const deployed = tier !== "local" && tier !== "effigy" && tier !== "test";
	const configDir =
		options.configDir ??
		(env.CONFIG_DIR?.trim() ||
			(options.projectRoot !== undefined
				? resolve(options.projectRoot, "config")
				: findConfigDir()));
	const localPath = join(configDir, "local.toml");
	if (deployed && existsSync(localPath)) warn("local.toml is ignored when deployed");

	const files = [
		{ name: "default.toml", required: true },
		{ name: `${envName}.toml`, required: deployed },
	];
	if (!deployed && tier !== "test" && envName !== "local") {
		files.push({ name: "local.toml", required: false });
	}

	const merged: ConfigTable = {};
	for (const { name, required } of files) {
		const file = readConfigFile(join(configDir, name), required, error);
		if (!file) continue;
		if (deployed) {
			for (const path of [...new Set([...FILE_SECRET_PATHS, ...(options.secretPaths ?? [])])]) {
				if (isSet(readDottedValue(file, path)))
					error(path, `secret set in ${name}; use an environment binding`);
			}
		}
		mergeTables(merged, file);
	}
	const config = decodeConfig(merged, error);

	const skipPublicUrlParts =
		tier === "effigy" && Boolean(env.EFFIGY_PROFILE_API_PUBLIC_URL?.trim());
	applyEnvBindings(config, env, deployed, error, warn, skipPublicUrlParts);
	const namespaces = readDottedValue(config, "app.namespaces");
	for (const [path, value] of Object.entries(options.envOverrides ?? {})) {
		if (value === undefined) continue;
		const separator = path.indexOf(".");
		const namespace = path.slice(0, separator);
		if (separator < 1 || !Array.isArray(namespaces) || !namespaces.includes(namespace)) {
			error(path, "an app environment binding must target a declared app namespace");
			continue;
		}
		try {
			setDottedValue(config, path, value);
		} catch {
			error(path, "cannot apply app environment binding");
		}
	}
	if (tier === "effigy") applyProfile(config, env, error);
	validateProfileRoles(config, error);
	deriveDefaults(config);
	validateUrls(config, error);
	validatePostgresPooling(config, error);
	if (deployed) validateDeployed(config, options.require ?? [], error);
	if (
		tier === "prod" &&
		readDottedValue(config, "services.email.adapter") === "smtp" &&
		readDottedValue(config, "services.email.smtp_tls") !== "required"
	) {
		error("services.email.smtp_tls", "must be required in production");
	}
	if (issues.length) throw new ConfigLoadError(issues, warnings);
	return { env: tier, envName, config, warnings };
}

/** A zero statement cache uses unnamed statements, which are unsafe behind a transaction pooler. */
function validatePostgresPooling(config: ConfigTable, error: AddIssue): void {
	if (
		readDottedValue(config, "services.postgres.pooling") === "transaction" &&
		readDottedValue(config, "services.postgres.statement_cache_capacity") === 0
	) {
		error(
			"services.postgres.statement_cache_capacity",
			"must be greater than 0 with transaction pooling",
		);
	}
}

function deriveDefaults(config: ConfigTable): void {
	const version = readDottedValue(config, "app.urls.api_version");
	const supported = readDottedValue(config, "app.urls.supported_versions");
	if (typeof version === "string" && Array.isArray(supported) && supported.length === 0) {
		setDottedValue(config, "app.urls.supported_versions", [version]);
	}
	const name = readDottedValue(config, "app.name");
	if (typeof name === "string") {
		for (const path of ["services.email.app_name", "auth.webauthn_rp_name", "auth.totp_issuer"]) {
			if (readDottedValue(config, path) === undefined) setDottedValue(config, path, name);
		}
	}
	const front = readDottedValue(config, "app.urls.front_url");
	if (
		front &&
		parseWebUrl(front) &&
		readDottedValue(config, "services.email.app_url") === undefined
	) {
		setDottedValue(config, "services.email.app_url", front);
	}
	const rpOrigins = readDottedValue(config, "auth.webauthn_rp_origins");
	if (
		readDottedValue(config, "auth.webauthn_rp_id") &&
		Array.isArray(rpOrigins) &&
		rpOrigins.length === 0
	) {
		const admin = readDottedValue(config, "app.urls.admin_url");
		const origins = [front, admin].flatMap((value) => {
			const url = parseWebUrl(value);
			return url ? [url.origin] : [];
		});
		setDottedValue(config, "auth.webauthn_rp_origins", [...new Set(origins)]);
	}
}

function validateUrls(config: ConfigTable, error: AddIssue): void {
	const apiVersion = readDottedValue(config, "app.urls.api_version");
	const supportedVersions = readDottedValue(config, "app.urls.supported_versions");
	if (
		typeof apiVersion === "string" &&
		Array.isArray(supportedVersions) &&
		!supportedVersions.includes(apiVersion)
	) {
		error("app.urls.api_version", "must be listed in app.urls.supported_versions");
	}
	const apiPath = "app.urls.api_base_url";
	const baseUrl = readDottedValue(config, apiPath);
	if (
		typeof baseUrl === "string" &&
		!parseWebUrl(baseUrl) &&
		!/^\/(?![/\\])[^\s\\\p{Cc}]*$/u.test(baseUrl)
	) {
		error(apiPath, "expected an absolute http(s) URL or a root-relative path");
	}
	for (const path of [
		"app.urls.front_url",
		"app.urls.admin_url",
		"services.email.app_url",
		"services.s3.endpoint_url",
		"services.s3.public_base_url",
		"services.s3.presign_url_base",
		"auth.google_redirect_uri",
		"observability.error_tracking.public_ingest",
	]) {
		const value = readDottedValue(config, path);
		if (value !== undefined && !parseWebUrl(value)) error(path, "expected an absolute http(s) URL");
	}
	const connect = readDottedValue(config, "observability.error_tracking.connect_origin");
	const connectUrl = parseWebUrl(connect);
	if (
		connect !== undefined &&
		(!connectUrl || (connectUrl.rest !== "" && connectUrl.rest !== "/"))
	) {
		error("observability.error_tracking.connect_origin", "expected an http(s) origin with no path");
	}
	const cors = readDottedValue(config, "web.cors.allowed_origins");
	if (Array.isArray(cors)) {
		for (const [index, value] of cors.entries()) {
			if (value !== "*" && parseWebUrl(value)?.rest !== "") {
				error(
					`web.cors.allowed_origins[${index}]`,
					"expected an http(s) origin with no path or trailing slash",
				);
			}
		}
	}

	const rpId = readDottedValue(config, "auth.webauthn_rp_id");
	const origins = readDottedValue(config, "auth.webauthn_rp_origins");
	if (!Array.isArray(origins)) return;
	if (typeof rpId !== "string") {
		if (origins.length) error("auth.webauthn_rp_id", "required when origins are set");
		return;
	}
	const rpHost = rpId.toLowerCase();
	if (!/^[\da-z_.-]+$/i.test(rpHost)) {
		error("auth.webauthn_rp_id", "expected a host name without scheme or port");
		return;
	}
	if (!origins.length)
		error("auth.webauthn_rp_origins", "set it, or app.urls.front_url or admin_url");
	for (const [index, value] of origins.entries()) {
		const url = parseWebUrl(value);
		if (
			url &&
			(url.rest === "" || url.rest === "/") &&
			(url.host === rpHost || url.host.endsWith("." + rpHost)) &&
			(url.scheme === "https:" || isLoopback(url.host))
		)
			continue;
		error(
			`auth.webauthn_rp_origins[${index}]`,
			"must be an https origin (or http loopback) on the RP ID or its subdomain",
		);
	}
}

function isLoopback(host: string): boolean {
	const name = host.replace(/\.$/, "");
	return (
		name === "localhost" ||
		name.endsWith(".localhost") ||
		/^127(?:\.\d{1,3}){3}$/.test(name) ||
		name === "0.0.0.0" ||
		name === "[::1]" ||
		name === "[::]" ||
		/^\[::ffff:(?:7f[\da-f]{2}:[\da-f]{1,4}|0:0)\]$/.test(name)
	);
}

function validateDeployed(
	config: ConfigTable,
	services: readonly Service[],
	error: AddIssue,
): void {
	const get = (path: string) => readDottedValue(config, path);
	const required = (path: string, subject = path) => {
		if (!isSet(get(path))) error(subject, "required when deployed");
	};
	const local = (host: string) => {
		const name = host.toLowerCase().replace(/\.$/, "");
		return isLoopback(name) || name === "test" || name.endsWith(".test");
	};
	for (const service of services) {
		switch (service) {
			case "Postgres":
				if (
					get("services.postgres.pooling") === "transaction" &&
					!isSet(get("services.postgres.migration_url"))
				)
					error("MIGRATION_DATABASE_URL", "required for transaction pooling when deployed");
				required("services.postgres.url", "DATABASE_URL");
				break;
			case "Web": {
				const origins = get("web.cors.allowed_origins");
				if (Array.isArray(origins)) {
					if (!origins.length) error("web.cors.allowed_origins", "required when deployed");
					for (const [index, origin] of origins.entries()) {
						const url = parseWebUrl(origin);
						if ((!url && origin !== "*") || (url && url.scheme === "https:" && !local(url.host)))
							continue;
						error(
							`web.cors.allowed_origins[${index}]`,
							"deployed origins must be https, with no wildcard, loopback or .test host",
						);
					}
				}
				for (const path of ["web.cookies.secure", "web.cookies.csrf_protection"])
					if (get(path) === false) error(path, "must be true when deployed");
				for (const path of ["app.urls.api_base_url", "app.urls.front_url", "app.urls.admin_url"]) {
					const url = parseWebUrl(get(path));
					if (url && local(url.host)) error(path, "must not be a local host when deployed");
				}
				break;
			}
			case "Auth": {
				for (const [path, key] of [
					["auth.jwt_private_key", "AUTH_JWT_PRIVATE_KEY"],
					["auth.jwt_public_key", "AUTH_JWT_PUBLIC_KEY"],
					["auth.encryption_key", "ENCRYPTION_KEY"],
				])
					required(path, key);
				const rp = get("auth.webauthn_rp_id");
				if (!isSet(rp)) error("auth.webauthn_rp_id", "required when deployed");
				else if (typeof rp === "string" && local(rp))
					error("auth.webauthn_rp_id", "must not be localhost when deployed");
				break;
			}
			case "Email": {
				const from = get("services.email.default_from");
				if (!isSet(from)) error("services.email.default_from", "required when deployed");
				else if (
					typeof from === "string" &&
					!/^[^@\s\p{Cc}]+@[^@\s\p{Cc}]+\.[^@\s\p{Cc}]*$/u.test(from)
				)
					error("services.email.default_from", "not a valid email address");
				const adapter = get("services.email.adapter");
				if (adapter === "noop") error("services.email.adapter", "noop is refused when deployed");
				if (adapter === "smtp") {
					const host = get("services.email.smtp_host");
					if (!isSet(host)) error("services.email.smtp_host", "required when deployed");
					else if (typeof host === "string" && isLoopback(host.toLowerCase()))
						error("services.email.smtp_host", "must not be loopback when deployed");
					if (
						isSet(get("services.email.smtp_username")) !==
						isSet(get("services.email.smtp_password"))
					)
						error(
							"services.email.smtp_username",
							"set both SMTP_USERNAME and SMTP_PASSWORD, or neither",
						);
				}
				break;
			}
			case "S3":
				if (!isSet(get("services.s3.bucket")) && !get("services.s3.allow_noop"))
					error("services.s3.bucket", "required unless allow_noop is set");
				if (get("services.s3.public_read"))
					error("services.s3.public_read", "must be false when deployed");
				break;
		}
	}
}
