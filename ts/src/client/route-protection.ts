export interface RouteProtectionConfig {
	publicPaths: string[];
	loginPath?: string;
	useRedirectTo?: boolean;
	redirectToParam?: string;
}

export interface LoginRedirectOptions {
	loginPath?: string;
	useRedirectTo?: boolean;
	redirectToParam?: string;
}

const MAX_DECODE_ITERATIONS = 3;
// eslint-disable-next-line no-control-regex
const UNSAFE_REDIRECT_CHAR = /[\\\u0000-\u001f\u007f]/;

function decodeToFixpoint(value: string, maxIterations = MAX_DECODE_ITERATIONS): string | null {
	let decoded = value;
	for (let i = 0; i < maxIterations; i++) {
		let next: string;
		try {
			next = decodeURIComponent(decoded);
		} catch {
			return null;
		}
		if (next === decoded) {
			return decoded;
		}
		decoded = next;
	}

	// Reject inputs that still change (or become malformed) after max iterations.
	try {
		return decodeURIComponent(decoded) === decoded ? decoded : null;
	} catch {
		return null;
	}
}

/**
 * Mirror SvelteKit's `decode_pathname`: split on `%25`, `decodeURI` each
 * piece once, and rejoin with `%25` preserved. Decoding repeatedly would
 * turn `%256cogin` into `login`, a path the router never serves statically.
 */
function decodePathnameOnce(value: string): string | null {
	try {
		return value
			.split("%25")
			.map((piece) => decodeURI(piece))
			.join("%25");
	} catch {
		return null;
	}
}

// A preserved `%25` followed by two hex digits is a nested encoding: one
// more decode would manufacture a new escape. Fail closed on it.
const NESTED_PERCENT_ESCAPE = /%25[0-9a-f]{2}/i;

// Encoded `/` or `\`. SvelteKit routing splits on literal `/` only and never
// decodes `%2F`, so the gate must not decode it into a segment boundary.
const ENCODED_SEPARATOR = /%(2f|5c)/i;
// Encoded separator or encoded dot. An encoded dot segment (`%2E`, including
// double-encoded forms) must never make a path public either.
const ENCODED_SEPARATOR_OR_DOT = /%(2f|5c|2e)/i;

function hasEncodedEscapeAtAnyLayer(value: string, pattern: RegExp): boolean {
	let current = value;
	for (let i = 0; i <= MAX_DECODE_ITERATIONS; i++) {
		if (pattern.test(current)) {
			return true;
		}
		try {
			const next = decodeURIComponent(current);
			if (next === current) {
				return false;
			}
			current = next;
		} catch {
			return false;
		}
	}
	return pattern.test(current);
}

function isSafeSuffix(suffix: string): boolean {
	let decoded: string;
	try {
		decoded = decodeURIComponent(suffix);
	} catch {
		return false;
	}

	// Once the wire encoding is validated, unwrap nested ASCII escapes only
	// for inspection. A literal percent in a query value is valid data.
	for (let i = 1; i <= MAX_DECODE_ITERATIONS; i++) {
		if (UNSAFE_REDIRECT_CHAR.test(decoded)) return false;
		const next = decoded.replace(/%([0-7][0-9a-f])/gi, (_, hex: string) =>
			String.fromCharCode(Number.parseInt(hex, 16)),
		);
		if (next === decoded) return true;
		decoded = next;
	}
	return false;
}

/**
 * Percent-decode and collapse `.`/`..` segments so prefix matching cannot be
 * bypassed with encodings like `%2e%2e` or embedded traversal.
 *
 * Decoding matches the router exactly once (`decode_pathname` semantics):
 * reserved escapes such as `%2F` stay encoded instead of becoming segment
 * boundaries, and `%25` is preserved rather than decoded into a new escape.
 * A path containing an encoded separator (`%2F`/`%5C`, including
 * double-encoded forms) or a nested percent escape fails closed and
 * normalizes to `""`, since no public-path match on such a path can agree
 * with routing.
 */
export function normalizePath(path: string): string {
	if (hasEncodedEscapeAtAnyLayer(path, ENCODED_SEPARATOR)) {
		return "";
	}
	const decoded = decodePathnameOnce(path);
	if (decoded === null || NESTED_PERCENT_ESCAPE.test(decoded)) {
		return "";
	}
	return normalizeDecodedPath(decoded);
}

function normalizeDecodedPath(decoded: string): string {
	const withForwardSlashes = decoded.replace(/\\/g, "/");
	const segments = withForwardSlashes.split("/");
	const out: string[] = [];
	for (const segment of segments) {
		if (segment === "" || segment === ".") {
			continue;
		}
		if (segment === "..") {
			out.pop();
			continue;
		}
		out.push(segment);
	}

	const normalized = `/${out.join("/")}`;
	return withForwardSlashes.endsWith("/") && normalized !== "/" ? `${normalized}/` : normalized;
}

function stripTrailingSlash(path: string): string {
	return path.length > 1 && path.endsWith("/") ? path.slice(0, -1) : path;
}

/**
 * Resolve an untrusted redirect target (e.g. a `redirectTo` query param) to a
 * safe same-origin path. Accepts only single-leading-slash paths; rejects
 * protocol-relative targets (`//evil.com`), backslash variants, absolute URLs
 * with a scheme, control characters, and encoded traversal. Returns `fallback`
 * for anything unsafe.
 */
export function resolveRedirectTo(target: string | null | undefined, fallback = "/"): string {
	if (typeof target !== "string" || target.length === 0) {
		return fallback;
	}

	// Some callers pass an encoded redirect parameter. Unwrap it only until
	// we can see the path or the suffix, leaving the suffix's own encoding intact.
	let remainingDecodes = MAX_DECODE_ITERATIONS;
	while (!target.startsWith("/") && !/[?#]/.test(target) && remainingDecodes > 0) {
		try {
			const unwrapped = decodeURIComponent(target);
			if (unwrapped === target) return fallback;
			target = unwrapped;
			remainingDecodes--;
		} catch {
			return fallback;
		}
	}

	const suffixIndex = target.search(/[?#]/);
	const path = suffixIndex === -1 ? target : target.slice(0, suffixIndex);
	const suffix = suffixIndex === -1 ? "" : target.slice(suffixIndex);
	const decoded = decodeToFixpoint(path, remainingDecodes);
	if (decoded === null || UNSAFE_REDIRECT_CHAR.test(decoded) || !isSafeSuffix(suffix)) {
		return fallback;
	}
	if (!decoded.startsWith("/") || decoded.startsWith("//")) {
		return fallback;
	}
	if (decoded.split("/").some((segment) => segment === "..")) {
		return fallback;
	}

	const normalizedPath = normalizeDecodedPath(decoded).replace(/\?/g, "%3F").replace(/#/g, "%23");
	return `${normalizedPath}${suffix}`;
}

export function isPublicPath(path: string, publicPaths: string[]): boolean {
	// Fail closed: an encoded separator or dot segment (in any case, including
	// double-encoded forms) is never public, whatever the public list says.
	// The router never treats these as separators or dot segments, so letting
	// them match a public path would disagree with routing.
	if (path.includes("\\") || hasEncodedEscapeAtAnyLayer(path, ENCODED_SEPARATOR_OR_DOT)) {
		return false;
	}
	const normalized = normalizePath(path);
	if (!normalized) {
		return false;
	}
	const normalizedNoTrailing = stripTrailingSlash(normalized);

	return publicPaths.some((publicPath) => {
		if (publicPath.endsWith("/*")) {
			const base = stripTrailingSlash(publicPath.slice(0, -2));
			if (base === "") {
				return normalizedNoTrailing.startsWith("/");
			}
			return normalizedNoTrailing === base || normalizedNoTrailing.startsWith(`${base}/`);
		}
		return normalizedNoTrailing === stripTrailingSlash(publicPath);
	});
}

export function shouldProtectRoute(path: string, publicPaths: string[]): boolean {
	return !isPublicPath(path, publicPaths);
}

export function createLoginRedirect(url: URL, config?: LoginRedirectOptions | string): Response {
	const {
		loginPath = "/login",
		useRedirectTo = true,
		redirectToParam = "redirectTo",
	} = typeof config === "string" ? { loginPath: config } : (config ?? {});

	const loginUrl = new URL(loginPath, url.origin);

	if (useRedirectTo && url.pathname !== loginPath) {
		// Guard the producer too: a protocol-relative pathname (`//evil.com`)
		// must never be written into the redirect param. Keep the query string so
		// post-login navigation returns to the same state (filters, pagination).
		const safeTarget = resolveRedirectTo(`${url.pathname}${url.search}`, "");
		if (safeTarget) {
			loginUrl.searchParams.set(redirectToParam, safeTarget);
		}
	}

	return Response.redirect(loginUrl, 302);
}

export function createRouteProtection(config: RouteProtectionConfig) {
	const { publicPaths, ...redirectConfig } = config;

	return function protectRoute(url: URL): Response | null {
		if (shouldProtectRoute(url.pathname, publicPaths)) {
			return createLoginRedirect(url, redirectConfig);
		}
		return null;
	};
}
