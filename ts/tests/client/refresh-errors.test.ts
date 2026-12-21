import { describe, expect, it } from "vitest";
import { UnderlayHttpError } from "../../src/client/errors";
import {
	isAuthTokenInvalidError,
	isCsrfInvalidError,
	isRefreshRateLimitedError,
	isRefreshRevokedError,
	isTransientRefreshError,
} from "../../src/client/http";

function httpError(status: number, code = "test.error"): UnderlayHttpError {
	return new UnderlayHttpError(status, `HTTP ${status}`, {
		error: { code, message: `HTTP ${status}` },
	});
}

describe("client refresh error classification", () => {
	it("treats only 400, 401 and 403 as revoked", () => {
		for (const status of [400, 401, 403]) {
			const error = httpError(status);
			expect(isRefreshRevokedError(error)).toBe(true);
			expect(isTransientRefreshError(error)).toBe(false);
		}
		for (const status of [0, 404, 409, 422, 429, 500, 503]) {
			const error = httpError(status);
			expect(isRefreshRevokedError(error)).toBe(false);
			expect(isTransientRefreshError(error)).toBe(true);
		}
	});

	it("keeps statusless, network, 5xx and 429 failures transient and exposes 429", () => {
		expect(isTransientRefreshError(new TypeError("Failed to fetch"))).toBe(true);
		expect(isTransientRefreshError(new Error("refresh exploded"))).toBe(true);
		expect(isTransientRefreshError(new DOMException("Aborted", "AbortError"))).toBe(true);
		expect(isTransientRefreshError(httpError(503))).toBe(true);
		expect(isTransientRefreshError(httpError(0))).toBe(true);
		expect(isTransientRefreshError(httpError(429))).toBe(true);
		expect(isRefreshRateLimitedError(httpError(429))).toBe(true);
		expect(isRefreshRateLimitedError(httpError(503))).toBe(false);
	});

	it("accepts error-like objects as well as UnderlayHttpError", () => {
		expect(isRefreshRevokedError({ status: 403 })).toBe(true);
		for (const error of [
			httpError(403, "auth.csrf.invalid"),
			{ status: 403, code: "auth.csrf.invalid" },
			{ status: 403, envelope: { error: { code: "auth.csrf.invalid" } } },
		]) {
			expect(isCsrfInvalidError(error)).toBe(true);
			expect(isTransientRefreshError(error)).toBe(true);
		}
		expect(isCsrfInvalidError({ status: 401, code: "auth.csrf.invalid" })).toBe(false);
		expect(isTransientRefreshError({ status: 429 })).toBe(true);
		expect(isRefreshRateLimitedError({ status: 429 })).toBe(true);
		expect(isAuthTokenInvalidError({ status: 401, code: "auth.token_invalid" })).toBe(true);
		expect(isAuthTokenInvalidError(httpError(401, "auth.token_invalid"))).toBe(true);
		expect(isAuthTokenInvalidError(httpError(401, "auth.session_revoked"))).toBe(false);
		expect(isAuthTokenInvalidError(httpError(403, "auth.token_invalid"))).toBe(false);
	});
});
