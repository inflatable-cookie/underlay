import { UnderlayHttpError } from "./errors";

function errorStatus(error: unknown): number | undefined {
	if (typeof error === "object" && error !== null && "status" in error) {
		const status = (error as { status?: unknown }).status;
		if (typeof status === "number") return status;
	}
	return undefined;
}

function errorCode(error: unknown): string | undefined {
	if (error instanceof UnderlayHttpError) {
		return error.code;
	}
	if (typeof error === "object" && error !== null) {
		const direct = (error as { code?: unknown }).code;
		if (typeof direct === "string") return direct;
		const envelope = (error as { envelope?: { error?: { code?: unknown } } }).envelope;
		if (typeof envelope?.error?.code === "string") return envelope.error.code;
	}
	return undefined;
}

/**
 * A refresh endpoint refusal that ends the session: only 400, 401 and 403.
 * Other statuses (network/status 0, 429, 5xx) are temporary and keep the
 * stored session so a later attempt can recover.
 */
export function isRefreshRevokedError(error: unknown): boolean {
	const status = errorStatus(error);
	return status === 400 || status === 401 || status === 403;
}

/** A refresh endpoint 429, exposed separately so an app can show its notice. */
export function isRefreshRateLimitedError(error: unknown): boolean {
	return errorStatus(error) === 429;
}

/**
 * A compare-and-set rotation loser: the refresh endpoint reports
 * `401 auth.token_invalid`. Callers retry once after the winning rotation
 * has updated the cookie/token.
 */
export function isAuthTokenInvalidError(error: unknown): boolean {
	return errorStatus(error) === 401 && errorCode(error) === "auth.token_invalid";
}

/**
 * Refresh failures that may clear on their own: network errors (including
 * status 0), 429, 5xx and any other non-revoked HTTP status. Stored tokens
 * are preserved for these so a recoverable outage does not silently sign the
 * user out. Only 400, 401 and 403 are revoked.
 */
export function isTransientRefreshError(error: unknown): boolean {
	if (isRefreshRevokedError(error)) return false;
	if (error instanceof TypeError) return true;
	return errorStatus(error) !== undefined;
}
