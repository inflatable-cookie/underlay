import { parseWebUrl } from "./profile.js";
import { ENV_SECRET_BINDINGS, type AddIssue } from "./schema.js";
import { readDottedValue, setDottedValue, type ConfigTable, type ConfigValue } from "./tables.js";

const textBindings = {
	HOST: "server.host",
	COOKIE_DOMAIN: "web.cookies.domain",
	SMTP_HOST: "services.email.smtp_host",
	SMTP_USERNAME: "services.email.smtp_username",
	BLOB_S3_BUCKET: "services.s3.bucket",
	BLOB_S3_REGION: "services.s3.region",
	BLOB_S3_ENDPOINT_URL: "services.s3.endpoint_url",
	BLOB_S3_PUBLIC_URL_BASE: "services.s3.public_base_url",
	AUTH_GOOGLE_CLIENT_ID: "auth.google_client_id",
	AUTH_GOOGLE_REDIRECT_URI: "auth.google_redirect_uri",
	ERROR_TRACKING_ADAPTER: "observability.error_tracking.adapter",
};

const bridgedBindings = {
	LOG_LEVEL: "logging.level",
	EMAIL_ADAPTER: "services.email.adapter",
	SMTP_TLS: "services.email.smtp_tls",
	SES_REGION: "services.email.ses_region",
	SES_CONFIGURATION_SET: "services.email.ses_configuration_set",
};

const boolBindings = {
	COOKIE_SECURE: "web.cookies.secure",
	CSRF_PROTECTION: "web.cookies.csrf_protection",
	BLOB_S3_PATH_STYLE: "services.s3.path_style",
	BLOB_S3_PUBLIC_READ: "services.s3.public_read",
	ALLOW_NOOP_BLOB: "services.s3.allow_noop",
};

function integer(value: string, min: number, max = Number.MAX_SAFE_INTEGER): number | undefined {
	const parsed = Number(value);
	if (/^\+?\d+$/.test(value) && Number.isSafeInteger(parsed) && parsed >= min && parsed <= max) {
		return parsed;
	}
	return undefined;
}

export function applyEnvBindings(
	config: ConfigTable,
	env: NodeJS.ProcessEnv,
	deployed: boolean,
	error: AddIssue,
	warn: (message: string) => void,
	skipPublicUrlParts = false,
): void {
	const set = (path: string, value: ConfigValue) => setDottedValue(config, path, value);
	for (const [key, path] of Object.entries(textBindings)) {
		const value = env[key]?.trim();
		if (value) set(path, value);
	}
	for (const [key, path] of Object.entries(bridgedBindings)) {
		const value = env[key]?.trim();
		if (!value) continue;
		warn(`${key} is deprecated; set ${path} in config`);
		set(path, key === "EMAIL_ADAPTER" || key === "SMTP_TLS" ? value.toLowerCase() : value);
	}
	for (const [key, path] of Object.entries(boolBindings)) {
		const value = env[key]?.trim().toLowerCase();
		if (!value) continue;
		if (value === "true" || value === "1") set(path, true);
		else if (value === "false" || value === "0") set(path, false);
		else error(key, "expected true, false, 1 or 0");
	}
	for (const [key, path, max] of [
		["PORT", "server.port", 65535],
		["SHUTDOWN_TIMEOUT_SECS", "server.shutdown_timeout_secs", Number.MAX_SAFE_INTEGER],
		["SMTP_PORT", "services.email.smtp_port", 65535],
	] satisfies [string, string, number][]) {
		const text = env[key]?.trim();
		if (!text) continue;
		const value = integer(text, 0, max);
		if (value === undefined) error(key, `expected an integer from 0 to ${max}`);
		else set(path, value);
	}

	const origins = env.CORS_ORIGINS?.split(",")
		.map((entry) => entry.trim())
		.filter(Boolean);
	if (origins?.length) set("web.cors.allowed_origins", origins);

	const awsOverride = env.AWS_ACCESS_KEY_ID?.trim() || env.AWS_SECRET_ACCESS_KEY?.trim();
	for (const [key, path] of Object.entries(ENV_SECRET_BINDINGS)) {
		if (key === "TEST_DATABASE_URL" && deployed) continue;
		const value = env[key];
		if (key.startsWith("AWS_")) {
			if (!awsOverride) continue;
			// The environment replaces the complete credential set.
			if (!value?.trim()) {
				const s3 = readDottedValue(config, "services.s3");
				if (s3 && typeof s3 === "object" && !Array.isArray(s3)) {
					Reflect.deleteProperty(s3, path.slice("services.s3.".length));
				}
				continue;
			}
		}
		if (value?.trim()) set(path, value.replace(/^[\r\n]+|[\r\n]+$/g, ""));
	}

	const primaryProxy = env.TRUSTED_PROXY?.trim();
	const legacyProxy = env.TRUSTED_PROXY_MODE?.trim();
	if (!primaryProxy && legacyProxy) warn("TRUSTED_PROXY_MODE is deprecated; set TRUSTED_PROXY");
	const proxy = primaryProxy || legacyProxy || readDottedValue(config, "server.trusted_proxy");
	if (typeof proxy === "string") {
		const subject = primaryProxy
			? "TRUSTED_PROXY"
			: legacyProxy
				? "TRUSTED_PROXY_MODE"
				: "server.trusted_proxy";
		const [mode, ...args] = proxy.toLowerCase().split(":");
		const hops = args.length === 0 ? 1 : args.length === 1 ? integer(args[0] ?? "", 1) : undefined;
		const override = env.TRUSTED_PROXY_HOPS?.trim();
		const overrideHops = override ? integer(override, 1) : undefined;
		if (override && overrideHops === undefined)
			error("TRUSTED_PROXY_HOPS", "expected an integer of at least 1");
		if (hops !== undefined && ["forwarded-for", "x-forwarded-for", "xff"].includes(mode ?? "")) {
			set("server.trusted_proxy", { ForwardedFor: { hops: overrideHops ?? hops } });
		} else {
			const namedModes = new Map([
				["none", "None"],
				["off", "None"],
				["cloudflare", "Cloudflare"],
				["cf", "Cloudflare"],
				["real-ip", "RealIp"],
				["x-real-ip", "RealIp"],
				["realip", "RealIp"],
			]);
			const named = mode && args.length === 0 ? namedModes.get(mode) : undefined;
			if (!named) error(subject, "expected none, cloudflare, real-ip or forwarded-for[:hops]");
			else {
				set("server.trusted_proxy", named);
				if (overrideHops)
					warn("TRUSTED_PROXY_HOPS is ignored unless the proxy mode is forwarded-for");
			}
		}
	}

	if (!skipPublicUrlParts) {
		applyPublicUrlParts(config, env, error, warn);
	}
}

function applyPublicUrlParts(
	config: ConfigTable,
	env: NodeJS.ProcessEnv,
	error: AddIssue,
	warn: (message: string) => void,
): void {
	const host = env.PUBLIC_HOST?.trim();
	const port = env.PUBLIC_PORT?.trim();
	const scheme = env.PUBLIC_SCHEME?.trim();
	if (!host && !port && !scheme) return;
	warn("PUBLIC_HOST, PUBLIC_PORT and PUBLIC_SCHEME are deprecated; set app.urls.api_base_url");

	const current = parseWebUrl(readDottedValue(config, "app.urls.api_base_url"));
	const hostname = host || current?.host;
	if (!hostname) {
		warn("PUBLIC_PORT and PUBLIC_SCHEME are ignored without PUBLIC_HOST");
		return;
	}
	if (scheme && scheme !== "http" && scheme !== "https") {
		error("PUBLIC_SCHEME", "expected http or https");
		return;
	}
	if (port && integer(port, 0, 65535) === undefined) {
		error("PUBLIC_PORT", "expected a port number from 0 to 65535");
		return;
	}
	const protocol = scheme
		? scheme + ":"
		: (!host && current?.scheme) ||
			(["localhost", "127.0.0.1", "0.0.0.0"].includes(hostname) ? "http:" : "https:");
	const selectedPort = port || (!host && current?.port);
	const suffix = current?.rest ?? "";
	const url = parseWebUrl(
		`${protocol}//${hostname}${selectedPort ? ":" + selectedPort : ""}${suffix}`,
	);
	if (url) setDottedValue(config, "app.urls.api_base_url", url.origin + url.rest);
	else
		error(
			"app.urls.api_base_url",
			"PUBLIC_HOST, PUBLIC_PORT and PUBLIC_SCHEME must form an absolute http(s) URL",
		);
}
