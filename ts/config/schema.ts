import { isTable, type ConfigTable, type ConfigValue } from "./tables.js";

// Defaults for the shared TOML fields in Contract 031. An empty default is optional.
const defaults: ConfigTable = {
	app: {
		name: "",
		namespaces: [],
		profile_roles: [],
		urls: {
			api_base_url: "",
			front_url: "",
			admin_url: "",
			api_version: "",
			supported_versions: [],
		},
	},
	server: {
		host: "127.0.0.1",
		port: 3000,
		shutdown_timeout_secs: 15,
		trusted_proxy: "none",
	},
	logging: {
		level: "info",
	},
	web: {
		cors: {
			allowed_origins: [],
		},
		cookies: {
			domain: "",
			secure: true,
			same_site: "lax",
			prefix: "",
			csrf_protection: true,
		},
	},
	services: {
		postgres: {
			url: "",
			test_url: "",
			pooling: "session",
			statement_cache_capacity: 0,
			max_connections: 10,
			min_connections: 1,
			acquire_timeout_secs: 30,
			idle_timeout_secs: 600,
		},
		email: {
			adapter: "noop",
			default_from: "",
			support_email: "",
			app_name: "",
			app_url: "",
			templates_dir: "templates/emails",
			smtp_host: "",
			smtp_port: 587,
			smtp_username: "",
			smtp_tls: "required",
			ses_region: "",
			ses_configuration_set: "",
		},
		s3: {
			bucket: "",
			region: "us-east-1",
			endpoint_url: "",
			public_base_url: "",
			presign_url_base: "",
			path_style: false,
			public_read: false,
			allow_noop: false,
			access_key_id: "",
			secret_access_key: "",
		},
	},
	auth: {
		webauthn_rp_id: "",
		webauthn_rp_origins: [],
		webauthn_rp_name: "",
		google_client_id: "",
		google_redirect_uri: "",
		jwt_access_token_lifetime_minutes: 15,
		jwt_refresh_token_lifetime_days: 30,
		jwt_issuer: "underlay",
		jwt_audience: "",
		jwt_leeway_seconds: 30,
		totp_issuer: "",
		password_min_length: 12,
		argon2_memory_kb: 65536,
		argon2_iterations: 3,
		argon2_parallelism: 4,
		login_rate_limit_per_hour: 10,
		register_rate_limit_per_hour: 5,
		password_change_rate_limit_per_hour: 5,
		passkey_register_rate_limit_per_hour: 5,
		passkey_login_rate_limit_per_hour: 10,
		refresh_rate_limit_per_hour: 60,
		refresh_fingerprint_strict: true,
		max_totp_attempts: 5,
		max_email_code_attempts: 5,
		max_backup_code_attempts: 5,
		max_email_codes_per_hour: 5,
		rate_limit_cleanup_interval_secs: 300,
		rate_limit_retry_after_short_secs: 60,
		rate_limit_retry_after_long_secs: 300,
		max_failed_logins: 5,
		lockout_duration_secs: 900,
		totp_state_timeout_secs: 300,
		email_state_timeout_secs: 600,
		verification_session_timeout_secs: 300,
		email_code_expiry_secs: 600,
		absolute_session_timeout_days: 30,
		security_alert_window_secs: 600,
		security_alert_cooldown_secs: 1800,
		security_alert_failed_attempts_threshold: 20,
		security_alert_distinct_users_threshold: 5,
		security_alert_lockouts_threshold: 3,
	},
	observability: {
		error_tracking: {
			adapter: "",
			public_ingest: "",
			connect_origin: "",
			public_auth: "",
			release: "",
		},
	},
};

export const FILE_SECRET_PATHS = [
	"services.postgres.url",
	"services.postgres.test_url",
	"services.s3.access_key_id",
	"services.s3.secret_access_key",
];

export const ENV_SECRET_BINDINGS = {
	DATABASE_URL: "services.postgres.url",
	MIGRATION_DATABASE_URL: "services.postgres.migration_url",
	TEST_DATABASE_URL: "services.postgres.test_url",
	AWS_ACCESS_KEY_ID: "services.s3.access_key_id",
	AWS_SECRET_ACCESS_KEY: "services.s3.secret_access_key",
	AWS_SESSION_TOKEN: "services.s3.session_token",
	SMTP_PASSWORD: "services.email.smtp_password",
	AUTH_JWT_PRIVATE_KEY: "auth.jwt_private_key",
	AUTH_JWT_PUBLIC_KEY: "auth.jwt_public_key",
	ENCRYPTION_KEY: "auth.encryption_key",
	AUTH_OAUTH_SECRET_KEY: "auth.oauth_secret_key",
	AUTH_GOOGLE_CLIENT_SECRET: "auth.google_client_secret",
	ERROR_TRACKING_DSN: "observability.error_tracking.dsn",
	ERROR_TRACKING_AUTH: "observability.error_tracking.auth",
};

export const SHARED_SECRET_PATHS = Object.values(ENV_SECRET_BINDINGS);

export type AddIssue = (subject: string, message: string) => void;

function decodeShared(
	config: ConfigTable,
	shape: ConfigTable,
	error: AddIssue,
	parent = "",
): ConfigTable {
	const result: ConfigTable = {};
	for (const [key, fallback] of Object.entries(shape)) {
		const path = parent + key;
		let value = Object.hasOwn(config, key) ? config[key] : undefined;
		if (isTable(fallback)) {
			if (value !== undefined && !isTable(value)) error(path, "expected a table");
			result[key] = decodeShared(isTable(value) ? value : {}, fallback, error, path + ".");
			continue;
		}

		if (typeof value === "string") value = value.trim() || undefined;
		if (path === "services.postgres.statement_cache_capacity") {
			if (value === undefined) continue;
			if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
				error(path, "expected a non-negative integer");
				continue;
			}
		}
		if (
			path === "services.postgres.pooling" &&
			value !== undefined &&
			value !== "session" &&
			value !== "transaction"
		) {
			error(path, "expected session or transaction");
			continue;
		}
		if (Array.isArray(fallback)) {
			if (Array.isArray(value) && value.every((item) => typeof item === "string")) {
				result[key] = value.map((item) => item.trim()).filter(Boolean);
			} else {
				if (value !== undefined) error(path, "expected a list of strings");
				result[key] = [];
			}
		} else if (value === undefined || typeof value === typeof fallback) {
			const selected = value ?? fallback;
			if (selected !== "") result[key] = selected;
		} else {
			error(path, `expected a ${typeof fallback}`);
			if (fallback !== "") result[key] = fallback;
		}
	}
	if (parent) {
		for (const key of Object.keys(config)) {
			if (!Object.hasOwn(shape, key)) error(parent + key, "unknown config key");
		}
	}
	return result;
}

export function decodeConfig(config: ConfigTable, error: AddIssue): ConfigTable {
	const result = decodeShared(config, defaults, error);
	const postgres =
		isTable(result.services) && isTable(result.services.postgres)
			? result.services.postgres
			: undefined;
	if (
		postgres?.pooling === "transaction" &&
		typeof postgres.statement_cache_capacity === "number" &&
		postgres.statement_cache_capacity !== 0
	) {
		error("services.postgres.statement_cache_capacity", "must be 0 with transaction pooling");
	}
	const app = result.app;
	const namespaces = isTable(app) && Array.isArray(app.namespaces) ? app.namespaces : [];
	if (namespaces.some((name) => typeof name === "string" && Object.hasOwn(defaults, name))) {
		error("app.namespaces", "cannot list a table Underlay owns");
	}
	for (const [key, value] of Object.entries(config)) {
		if (Object.hasOwn(defaults, key)) continue;
		if (!namespaces.includes(key)) {
			error(key, "unknown top-level table; list app tables in app.namespaces");
		} else if (!isTable(value)) {
			error(key, "expected a table");
		} else {
			result[key] = value;
		}
	}
	return result;
}

export function isSet(value: ConfigValue | undefined): boolean {
	return value !== undefined && (typeof value !== "string" || value.trim() !== "");
}
