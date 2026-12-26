import { UnderlayHttpError, isErrorEnvelope } from "./errors";
import { headersToRecord, hasHeader, setHeaderIfMissing } from "./http-headers.js";
import { isTransientRefreshError } from "./refresh-errors.js";
import { getSessionCoordinator, type SessionCoordinator } from "./session.js";
import type {
	HttpClient,
	HttpClientOptions,
	HttpMethod,
	HttpRequest,
	HttpRequestOptions,
	HttpResponse,
	RefreshResult,
} from "./http-types.js";

/**
 * Lowercased media type of a response, or `null` when the server sent no
 * usable `Content-Type`. Parameters such as `; charset=utf-8` are dropped.
 */
function responseMediaType(res: Response): string | null {
	const raw = res.headers?.get?.("content-type");
	if (typeof raw !== "string") {
		return null;
	}
	const mediaType = raw.split(";", 1)[0]?.trim().toLowerCase() ?? "";
	return mediaType === "" ? null : mediaType;
}

/**
 * JSON and structured-suffix types (`application/json`,
 * `application/problem+json`, `application/ld+json`, ...).
 */
function isJsonMediaType(mediaType: string | null): boolean {
	if (mediaType === null) {
		return false;
	}
	return mediaType.endsWith("/json") || mediaType.endsWith("+json");
}

/**
 * Read a response whose `Content-Type` is missing. Untyped bodies are read as
 * text and only parsed as JSON when they actually are JSON, so empty and
 * non-JSON responses stay plain values instead of becoming parse errors.
 */
async function readUntypedBody(res: Response): Promise<unknown> {
	if (typeof res.text === "function") {
		const text = await res.text();
		if (text.trim() === "") {
			return null;
		}
		try {
			return JSON.parse(text) as unknown;
		} catch {
			return text;
		}
	}
	if (typeof res.json === "function") {
		return await res.json();
	}
	return null;
}

function retryAfterSeconds(
	res: Response,
	envelope?: { error: { retry_after_secs?: unknown } },
): number | undefined {
	const raw = res.headers?.get?.("retry-after")?.trim();
	if (raw && /^\d+$/.test(raw)) return Number(raw);
	if (raw) {
		const date = Date.parse(raw);
		if (Number.isFinite(date)) return Math.max(0, Math.ceil((date - Date.now()) / 1000));
	}
	const fallback = envelope?.error.retry_after_secs;
	return typeof fallback === "number" && Number.isFinite(fallback) && fallback >= 0
		? fallback
		: undefined;
}

function requestAborted(): UnderlayHttpError {
	return new UnderlayHttpError(0, "Request aborted", {
		error: { code: "aborted", message: "Request aborted" },
	});
}

export function sessionChangedError(): UnderlayHttpError {
	return new UnderlayHttpError(0, "Session changed while preparing request", {
		error: {
			code: "session_changed",
			message: "Session changed while preparing request",
		},
	});
}

function waitForRefresh<T>(refresh: Promise<T>, signal: AbortSignal | undefined): Promise<T> {
	if (!signal) return refresh;

	// A caller can stop waiting without aborting refresh for other requests.
	return new Promise((resolve, reject) => {
		const abort = () => {
			signal.removeEventListener("abort", abort);
			reject(requestAborted());
		};
		signal.addEventListener("abort", abort, { once: true });
		void refresh.then(resolve, reject).finally(() => signal.removeEventListener("abort", abort));
		if (signal.aborted) abort();
	});
}

function assertValidTimeoutMs(value: number, label: string): number {
	if (!Number.isFinite(value) || value <= 0) {
		throw new RangeError(`${label} must be a positive finite number of milliseconds, got ${value}`);
	}
	return value;
}

function waitForRetry(backoffMs: number, signal: AbortSignal | undefined): Promise<void> {
	return new Promise((resolve, reject) => {
		const abort = () => {
			clearTimeout(timer);
			signal?.removeEventListener("abort", abort);
			reject(requestAborted());
		};
		const timer = setTimeout(() => {
			signal?.removeEventListener("abort", abort);
			resolve();
		}, backoffMs);
		signal?.addEventListener("abort", abort, { once: true });
		if (signal?.aborted) abort();
	});
}

interface HttpClientHooks {
	assertSession?: () => void;
	prepareUnauthorizedRetry?: (headers: Record<string, string>) => Promise<Record<string, string>>;
}

export function resolveRequestUrl(path: string, baseUrl: string): URL {
	const base = new URL(baseUrl);
	const mount = base.pathname.endsWith("/") ? base.pathname : base.pathname + "/";
	base.pathname = mount;
	base.search = "";
	base.hash = "";

	const normalized = path.replace(/[\t\r\n]/g, "").trim();
	if (/^[\\/]{2}/.test(normalized)) {
		throw new Error("Protocol-relative request URLs are not allowed");
	}
	const url = /^[a-z][a-z\d+.-]*:/i.test(normalized)
		? new URL(normalized)
		: new URL("./" + normalized.replace(/^[\\/]/, ""), base);

	if (url.protocol !== base.protocol || url.origin !== base.origin) {
		throw new Error("Request URL must use the configured origin");
	}
	if (!url.pathname.startsWith(mount) && url.pathname !== mount.slice(0, -1)) {
		throw new Error("Request URL must stay within the configured mount path");
	}
	return url;
}

export function createHttpClientInternal(
	options: HttpClientOptions,
	hooks: HttpClientHooks = {},
): HttpClient {
	const fetchImpl = options.fetch ?? globalThis.fetch;
	const timeoutMs = assertValidTimeoutMs(options.timeoutMs ?? 8000, "timeoutMs");
	const maxRetries = options.maxRetries ?? 3;
	const retryStatuses = new Set([502, 503, 504, ...(options.retryStatuses ?? [])]);
	const debug = options.debug ?? false;
	const credentials = options.credentials ?? "omit";

	const authOptions = options.auth === false ? undefined : options.auth;
	let sessionCoordinator: SessionCoordinator | null = null;
	if (!(options.auth === false) && options.session !== false && !authOptions) {
		if (options.session) {
			sessionCoordinator = options.session;
		} else {
			sessionCoordinator = getSessionCoordinator(options.baseUrl);
		}
	}

	function log(...args: unknown[]): void {
		if (debug) {
			console.log("[HTTP]", ...args);
		}
	}

	const tokenStore = authOptions?.tokenStore;

	const getAccessToken =
		authOptions?.getAccessToken ??
		(tokenStore ? () => tokenStore.getAccessToken() : undefined) ??
		(sessionCoordinator ? sessionCoordinator.getTokenProvider() : undefined);
	const setAccessToken =
		authOptions?.setAccessToken ??
		(tokenStore ? (t: string | null) => tokenStore.setAccessToken(t) : undefined);

	const getRefreshToken =
		authOptions?.getRefreshToken ??
		(tokenStore ? () => tokenStore.getRefreshToken() : async () => null);
	const setRefreshToken =
		authOptions?.setRefreshToken ??
		(tokenStore ? (t: string | null) => tokenStore.setRefreshToken(t) : undefined);

	let refreshInFlight: Promise<RefreshResult> | null = null;

	/**
	 * Resolve the per-attempt timeout for one method: a numeric
	 * `timeoutForMethod` result wins, `null` disables the client deadline
	 * (caller `AbortSignal` cancellation still applies), and `undefined`
	 * falls back to `timeoutMs`.
	 */
	function resolveTimeoutMsForMethod(method: HttpMethod): number | null {
		const perMethod = options.timeoutForMethod?.(method);
		if (perMethod === null) return null;
		if (perMethod !== undefined) {
			return assertValidTimeoutMs(perMethod, `timeoutForMethod(${method})`);
		}
		return timeoutMs;
	}

	async function rawRequest<T>(
		req: HttpRequest,
		opts?: HttpRequestOptions,
		requestUrl = resolveRequestUrl(req.path, options.baseUrl),
		assertSession?: () => void,
	): Promise<HttpResponse<T>> {
		const url = requestUrl.toString();
		const headers: Record<string, string> = {
			...options.defaultHeaders,
			...req.headers,
		};

		setHeaderIfMissing(headers, "Accept", "application/json");

		let body: BodyInit | undefined;
		if (req.body !== undefined) {
			setHeaderIfMissing(headers, "Content-Type", "application/json");
			body = JSON.stringify(req.body);
		}

		// Determine if this request is idempotent (can be retried)
		const isIdempotent = req.method === "GET" || req.method === "DELETE";
		const callerSignal = opts?.signal;
		const effectiveTimeoutMs = resolveTimeoutMsForMethod(req.method);

		let retries = 0;

		while (true) {
			if (callerSignal?.aborted) throw requestAborted();
			assertSession?.();

			const controller = typeof AbortController !== "undefined" ? new AbortController() : undefined;
			let abortedByCaller = false;
			const abort = () => {
				if (controller?.signal.aborted) return;
				abortedByCaller = true;
				controller?.abort(callerSignal?.reason);
			};
			callerSignal?.addEventListener("abort", abort, { once: true });

			const timeout =
				controller != null && effectiveTimeoutMs != null
					? setTimeout(() => controller.abort(), effectiveTimeoutMs)
					: undefined;

			let retryStatus: number | undefined;

			try {
				log(req.method, requestUrl.pathname);

				const res = await fetchImpl(url, {
					method: req.method,
					headers,
					body,
					signal: controller?.signal ?? callerSignal,
					credentials,
				});

				const mediaType = responseMediaType(res);
				const hasJson = isJsonMediaType(mediaType);

				const acceptedStatuses = new Set(opts?.acceptedStatuses ?? []);
				const isAccepted = res.ok || acceptedStatuses.has(res.status);

				if (!isAccepted) {
					if (res.status === 401) options.onUnauthorized?.();
					let parsed: unknown;
					if (hasJson || mediaType === null) {
						try {
							parsed = hasJson ? await res.json() : await readUntypedBody(res);
						} catch (parseErr) {
							if (
								parseErr instanceof Error &&
								(parseErr.name === "AbortError" || controller?.signal.aborted === true)
							) {
								throw parseErr;
							}
							parsed = undefined;
						}
					}
					const envelope = isErrorEnvelope(parsed) ? parsed : undefined;
					const message = envelope?.error.message ?? `HTTP ${res.status}`;

					log(`Error response (${res.status}):`, envelope);

					// Check if we should retry this error
					const canRetry = isIdempotent && retryStatuses.has(res.status) && retries < maxRetries;

					if (canRetry) {
						retryStatus = res.status;
					} else {
						throw new UnderlayHttpError(
							res.status,
							message,
							envelope,
							retryAfterSeconds(res, envelope),
							res.headers?.get?.("x-request-id") ?? undefined,
						);
					}
				} else {
					const responseHeaders = headersToRecord(res.headers);

					if (res.status === 204 || res.status === 304) {
						return { status: res.status, headers: responseHeaders, body: null };
					}

					if (!hasJson) {
						if (mediaType === null) {
							return {
								status: res.status,
								headers: responseHeaders,
								body: (await readUntypedBody(res)) as T,
							};
						}
						return {
							status: res.status,
							headers: responseHeaders,
							body: (await res.text()) as unknown as T,
						};
					}

					try {
						return {
							status: res.status,
							headers: responseHeaders,
							body: (await res.json()) as T,
						};
					} catch (parseErr) {
						if (
							parseErr instanceof Error &&
							(parseErr.name === "AbortError" || controller?.signal.aborted === true)
						) {
							throw parseErr;
						}
						const message =
							parseErr instanceof Error
								? `Invalid JSON response: ${parseErr.message}`
								: "Invalid JSON response";
						throw new UnderlayHttpError(res.status, message, {
							error: {
								code: "invalid_json",
								message,
							},
						});
					}
				}
			} catch (err) {
				if (abortedByCaller) throw requestAborted();

				// If it's an HTTP error (not network/timeout), don't retry - we already handled that above
				if (err instanceof UnderlayHttpError) {
					throw err;
				}

				const isTimeout =
					err instanceof Error &&
					(err.name === "AbortError" || controller?.signal.aborted === true);
				if (isTimeout) {
					throw new UnderlayHttpError(0, "Request timed out", {
						error: {
							code: "timeout",
							message: "Request timed out",
						},
					});
				}

				const message = err instanceof Error ? err.message : "Network error";
				throw new UnderlayHttpError(0, message);
			} finally {
				callerSignal?.removeEventListener("abort", abort);
				if (timeout != null) {
					clearTimeout(timeout);
				}
			}

			if (retryStatus !== undefined) {
				assertSession?.();
				retries += 1;
				log("Retrying due to status", retryStatus);
				// Exponential backoff: 100ms, 200ms, 400ms, etc.
				const backoffMs = Math.min(100 * Math.pow(2, retries - 1), 3000);
				await waitForRetry(backoffMs, callerSignal);
			}
		}
	}

	async function rawRequestBody<T>(req: HttpRequest): Promise<T> {
		const response = await rawRequest<T>(req);
		return response.body as T;
	}

	async function rawRequestWithMeta<T>(
		req: HttpRequest,
		requestOptions?: HttpRequestOptions,
	): Promise<HttpResponse<T>> {
		return rawRequest<T>(req, requestOptions);
	}

	async function clearStoredTokens(): Promise<void> {
		if (tokenStore) {
			await tokenStore.clear();
		}
		if (authOptions?.setAccessToken) {
			await authOptions.setAccessToken(null);
		}
		if (authOptions?.setRefreshToken) {
			await authOptions.setRefreshToken(null);
		}
	}

	function authHeaders(
		input: HttpRequest["headers"],
		token: string | null,
	): Record<string, string> {
		const headers: Record<string, string> = { ...input };
		if (token) {
			setHeaderIfMissing(headers, "Authorization", `Bearer ${token}`);
		}
		return headers;
	}

	/**
	 * Run the configured refresh handler at most once across concurrent waiters.
	 * Token store writes and clears happen inside this promise so every waiter
	 * observes one rotation instead of repeating it (rotating refresh tokens
	 * revoke each other when written twice).
	 */
	async function runRefreshOnce(): Promise<RefreshResult> {
		if (refreshInFlight === null) {
			const refreshFn = authOptions?.refresh;
			if (!refreshFn) {
				throw new Error("No refresh handler configured");
			}
			refreshInFlight = (async () => {
				try {
					const refreshed = await refreshFn({
						rawRequest: rawRequestBody,
						rawRequestWithMeta,
						tokenStore,
						getRefreshToken: async () => (await getRefreshToken?.()) ?? null,
						setAccessToken: async (t) => {
							await setAccessToken?.(t);
						},
						setRefreshToken: async (t) => {
							await setRefreshToken?.(t);
						},
					});

					if (!refreshed.success) {
						await clearStoredTokens();
						return refreshed;
					}

					if (refreshed.accessToken !== undefined) {
						await setAccessToken?.(refreshed.accessToken);
					}
					if (refreshed.refreshToken !== undefined) {
						await setRefreshToken?.(refreshed.refreshToken);
					}
					return refreshed;
				} catch (refreshErr) {
					// A transient failure (5xx or network) must not discard a session
					// that may still be valid once the server recovers.
					if (!isTransientRefreshError(refreshErr)) {
						await clearStoredTokens();
					}
					throw refreshErr;
				}
			})().finally(() => {
				refreshInFlight = null;
			});
		}

		return await refreshInFlight;
	}

	async function requestWithMeta<T>(
		req: HttpRequest,
		requestOptions?: HttpRequestOptions,
	): Promise<HttpResponse<T>> {
		const signal = requestOptions?.signal;
		if (signal?.aborted) throw requestAborted();
		const requestUrl = resolveRequestUrl(req.path, options.baseUrl);
		hooks.assertSession?.();

		const hasExplicitAuth =
			hasHeader(req.headers ?? {}, "Authorization") ||
			hasHeader(options.defaultHeaders ?? {}, "Authorization");

		// Remember the token and session this attempt was built with. A 401 that
		// lands after another request rotated the token in the same session can
		// retry with the current token; a 401 from a logged-out or replaced session
		// must never trigger a refresh or replay against the next session.
		const startedSessionGeneration = sessionCoordinator?.getSessionGeneration() ?? null;
		const sessionChanged = () =>
			sessionCoordinator !== null &&
			sessionCoordinator.getSessionGeneration() !== startedSessionGeneration;
		const assertSession = () => {
			hooks.assertSession?.();
			if (sessionChanged()) throw sessionChangedError();
		};
		const tokenPromise =
			hasExplicitAuth || !getAccessToken
				? null
				: Promise.resolve().then(() => {
						assertSession();
						return getAccessToken();
					});
		const startedWithToken =
			tokenPromise === null ? null : ((await waitForRefresh(tokenPromise, signal)) ?? null);

		const attempt = (token: string | null, headers = req.headers) =>
			rawRequest<T>(
				{ ...req, headers: authHeaders(headers, token) },
				requestOptions,
				requestUrl,
				assertSession,
			);

		const prepareUnauthorizedRetry = () => {
			if (signal?.aborted) throw requestAborted();
			return hooks.prepareUnauthorizedRetry
				? waitForRefresh(hooks.prepareUnauthorizedRetry(req.headers ?? {}), signal)
				: req.headers;
		};

		const readCurrentToken = async (): Promise<string | null> =>
			sessionCoordinator
				? sessionCoordinator.getAccessToken()
				: getAccessToken
					? ((await waitForRefresh(
							Promise.resolve().then(() => getAccessToken()),
							signal,
						)) ?? null)
					: null;

		try {
			return await attempt(startedWithToken);
		} catch (err) {
			if (!(err instanceof UnderlayHttpError)) throw err;
			const assertRenewalSession = () => {
				hooks.assertSession?.();
				if (sessionChanged()) throw err;
			};

			const hasRefresh = sessionCoordinator
				? sessionCoordinator.canRefresh
				: Boolean(authOptions?.refresh);

			if (err.status !== 401 || hasExplicitAuth || !hasRefresh) {
				throw err;
			}

			assertRenewalSession();

			if (startedWithToken !== null) {
				const currentToken = await readCurrentToken();
				assertRenewalSession();
				if (currentToken !== null && currentToken !== startedWithToken) {
					const headers = await prepareUnauthorizedRetry();
					try {
						return await attempt(currentToken, headers);
					} catch (retryErr) {
						if (!(retryErr instanceof UnderlayHttpError) || retryErr.status !== 401) {
							throw retryErr;
						}
					}
				}
			}

			if (signal?.aborted) throw requestAborted();
			assertRenewalSession();

			if (sessionCoordinator) {
				const outcome = await waitForRefresh(sessionCoordinator.refresh(), signal);
				assertRenewalSession();
				if (outcome.status === "success") {
					const retryToken = sessionCoordinator.getAccessToken() ?? outcome.accessToken;
					return await attempt(retryToken, await prepareUnauthorizedRetry());
				}
				if (outcome.status === "temporary") throw outcome.error;
				throw err;
			}

			const refreshed = await waitForRefresh(runRefreshOnce(), signal);

			if (!refreshed.success) {
				throw err;
			}

			const retryToken = getAccessToken
				? ((await waitForRefresh(
						Promise.resolve().then(() => getAccessToken()),
						signal,
					)) ?? null)
				: null;
			return await attempt(retryToken, await prepareUnauthorizedRetry());
		}
	}

	async function request<T>(req: HttpRequest): Promise<T> {
		const response = await requestWithMeta<T>(req);
		return response.body as T;
	}

	return {
		request,
		requestWithMeta,
		get: (path, headers) => request({ method: "GET", path, headers }),
		getWithMeta: (path, headers, options) =>
			requestWithMeta({ method: "GET", path, headers }, options),
		post: (path, body, headers) => request({ method: "POST", path, body, headers }),
		put: (path, body, headers) => request({ method: "PUT", path, body, headers }),
		patch: (path, body, headers) => request({ method: "PATCH", path, body, headers }),
		delete: (path, headers) => request({ method: "DELETE", path, headers }),
	};
}
