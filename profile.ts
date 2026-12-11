import type { AddIssue } from "./schema.js";
import { readDottedValue, setDottedValue, type ConfigTable } from "./tables.js";

const roles = [
	{ role: "front", key: "EFFIGY_PROFILE_FRONT_PUBLIC_URL", path: "app.urls.front_url" },
	{ role: "admin", key: "EFFIGY_PROFILE_ADMIN_PUBLIC_URL", path: "app.urls.admin_url" },
	{ role: "api", key: "EFFIGY_PROFILE_API_PUBLIC_URL", path: "app.urls.api_base_url" },
];

const relatedUrls = [
	"services.email.app_url",
	"auth.google_redirect_uri",
	"observability.error_tracking.public_ingest",
	"observability.error_tracking.connect_origin",
	"services.s3.endpoint_url",
	"services.s3.public_base_url",
	"services.s3.presign_url_base",
];

const originLists = ["web.cors.allowed_origins", "auth.webauthn_rp_origins"];

const webUrlPattern = /^(https?):\/\/(\[[\da-f:.]+\]|[\da-z_.-]+)(?::(\d+))?([/?#].*)?$/i;

export function parseWebUrl(value: unknown) {
	if (typeof value !== "string" || /[\s\p{Cc}\\]/u.test(value)) return undefined;
	const match = webUrlPattern.exec(value);
	if (!match || (match[3] && (Number(match[3]) < 1 || Number(match[3]) > 65535))) return undefined;
	try {
		const url = new URL(value);
		return {
			origin: url.origin,
			host: url.hostname,
			scheme: url.protocol,
			port: url.port,
			rest: match[4] ?? "",
		};
	} catch {
		return undefined;
	}
}

export function profileOrigin(value: string): string | undefined {
	const url = parseWebUrl(value);
	if (url?.scheme === "https:" && (url.rest === "" || url.rest === "/")) return url.origin;
	return undefined;
}

function joinOrigin(origin: string, rest: string): string {
	return rest === "/" ? origin : origin + rest;
}

// `public_base_url` carries the bucket as its last path segment. A profile
// public URL that already ends in the bucket stays as it is.
function joinBucket(publicBase: string, bucket: string): string {
	const base = publicBase.replace(/\/+$/, "");
	return base.endsWith(`/${bucket}`) ? base : `${base}/${bucket}`;
}

export function validateProfileRoles(config: ConfigTable, error: AddIssue): void {
	const required = readDottedValue(config, "app.profile_roles");
	if (
		Array.isArray(required) &&
		required.some((name) => !roles.some(({ role }) => role === name))
	) {
		error("app.profile_roles", "expected api, front or admin");
	}
}

export function applyProfile(config: ConfigTable, env: NodeJS.ProcessEnv, error: AddIssue): void {
	const inputs = roles.map((role) => ({ ...role, value: env[role.key]?.trim() }));
	const required = readDottedValue(config, "app.profile_roles");
	if (
		Array.isArray(required) &&
		inputs.some(({ role, value }) => required.includes(role) && value)
	) {
		for (const { role, key, value } of inputs) {
			if (required.includes(role) && !value)
				error(key, "missing; app.profile_roles URLs must arrive together");
		}
	}

	// A role can share its declared origin with another. Front wins, then admin, then API.
	const swaps = new Map<string, string>();
	const hosts = new Map<string, string>();
	const replaced = new Set<string>();
	for (const { key, path, value } of inputs) {
		if (!value) continue;
		const origin = profileOrigin(value);
		if (!origin) {
			error(key, "expected an https origin with no path");
			continue;
		}
		const declared = parseWebUrl(readDottedValue(config, path));
		setDottedValue(config, path, joinOrigin(origin, declared?.rest ?? ""));
		replaced.add(path);
		if (!declared) continue;
		if (!swaps.has(declared.origin)) swaps.set(declared.origin, origin);
		if (!hosts.has(declared.host)) hosts.set(declared.host, new URL(origin).hostname);
	}

	const rewrite = (value: string): string => {
		const declared = parseWebUrl(value);
		const origin = declared && swaps.get(declared.origin);
		return origin && declared ? joinOrigin(origin, declared.rest) : value;
	};
	for (const path of [...roles.map(({ path }) => path), ...relatedUrls]) {
		const value = readDottedValue(config, path);
		if (typeof value === "string" && !replaced.has(path)) {
			setDottedValue(config, path, rewrite(value));
		}
	}
	for (const path of originLists) {
		const list = readDottedValue(config, path);
		if (Array.isArray(list) && list.every((item) => typeof item === "string")) {
			setDottedValue(config, path, list.map(rewrite));
		}
	}
	for (const path of ["auth.webauthn_rp_id", "web.cookies.domain"]) {
		const value = readDottedValue(config, path);
		if (typeof value !== "string") continue;
		const dot = path === "web.cookies.domain" && value.startsWith(".") ? "." : "";
		const host = hosts.get(value.slice(dot.length).toLowerCase());
		if (host) setDottedValue(config, path, dot + host);
	}

	const bucket = env.EFFIGY_PROFILE_BUCKET?.trim();
	const previousBucket = readDottedValue(config, "services.s3.bucket");
	if (bucket) setDottedValue(config, "services.s3.bucket", bucket);

	const s3Endpoint = env.EFFIGY_PROFILE_S3_ENDPOINT?.trim();
	const s3Public = env.EFFIGY_PROFILE_S3_PUBLIC_URL?.trim();
	if (s3Endpoint && s3Public) {
		const publicBase = s3Public.replace(/\/+$/, "");
		const activeBucket = bucket || (typeof previousBucket === "string" ? previousBucket : "");
		setDottedValue(config, "services.s3.endpoint_url", s3Endpoint.replace(/\/+$/, ""));
		setDottedValue(config, "services.s3.presign_url_base", publicBase);
		setDottedValue(
			config,
			"services.s3.public_base_url",
			activeBucket ? joinBucket(publicBase, activeBucket) : publicBase,
		);
		setDottedValue(config, "services.s3.path_style", true);
	} else if (s3Endpoint || s3Public) {
		error(
			"EFFIGY_PROFILE_S3_ENDPOINT",
			"EFFIGY_PROFILE_S3_ENDPOINT and EFFIGY_PROFILE_S3_PUBLIC_URL must arrive together",
		);
	} else if (bucket && typeof previousBucket === "string" && previousBucket) {
		// Without the URL pair only the bucket changes. When the bucket is
		// also part of the public URL, move that path with it so the two
		// stay consistent; otherwise leave the URL alone.
		const current = readDottedValue(config, "services.s3.public_base_url");
		if (typeof current === "string") {
			const trimmed = current.replace(/\/+$/, "");
			const base = trimmed.endsWith(`/${previousBucket}`)
				? trimmed.slice(0, -previousBucket.length - 1)
				: undefined;
			if (base !== undefined)
				setDottedValue(config, "services.s3.public_base_url", joinBucket(base, bucket));
		}
	}
}
