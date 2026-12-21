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
 * A refresh endpoint refusal that ends the session: 400, 401 and 403 except CSRF refusals.
 * Other statuses (network/status 0, 429, 5xx) are temporary and keep the
 * stored session so a later attempt can recover.
 */
export function isRefreshRevokedError(error: unknown): boolean {
	const status = errorStatus(error);
	return status === 400 || status === 401 || (status === 403 && !isCsrfInvalidError(error));
}

/** A CSRF refusal occurs before the refresh token is checked. */
export function isCsrfInvalidError(error: unknown): boolean {
	return errorStatus(error) === 403 && errorCode(error) === "auth.csrf.invalid";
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
 * Refresh failures that may clear on their own. HTTP 400, 401 and 403 refusals
 * are revoked except CSRF refusals; every other failure - statusless transport, abort, or
 * app errors as well as network/status 0, 429, 5xx, and other non-revoked
 * statuses - is temporary and preserves the stored session so a later attempt
 * can recover.
 */
export function isTransientRefreshError(error: unknown): boolean {
	return !isRefreshRevokedError(error);
}
