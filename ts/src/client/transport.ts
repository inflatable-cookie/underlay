import { createHttpClientInternal, resolveRequestUrl, sessionChangedError } from "./http-client.js";
import type { HttpClientOptions, HttpMethod, HttpResponse } from "./http.js";
import { UnderlayHttpError, isRateLimitedError } from "./errors.js";
import { isCsrfInvalidError } from "./refresh-errors.js";
import { hasHeader } from "./http-headers.js";
import type { CachePolicy, ResponseCache } from "./cache.js";
import { getSessionCoordinator, type SessionCoordinator } from "./session.js";

export interface OperationDescriptor {
	method: HttpMethod;
	path: string;
	auth: "required" | "optional" | "none";
	credentials?: RequestCredentials;
	csrf?: "cached-with-retry" | "fresh" | "cookie" | false;
	/** Opt in to response caching for a GET operation; omitted means uncached. */
	cache?: boolean | CachePolicy;
	/** Tags invalidated after this mutation succeeds. */
	invalidatesTags?: readonly string[];
}
export interface CallOptions {
	fetch?: typeof globalThis.fetch;
	accessToken?: string | null;
	signal?: AbortSignal;
	credentials?: RequestCredentials;
	headers?: Record<string, string>;
	requestId?: string;
	ifMatch?: string;
	ifNoneMatch?: string;
	idempotencyKey?: string;
	/** Per-call cache opt-in/override; `false` bypasses the cache. */
	cache?: boolean | CachePolicy;
	/** Additional tags invalidated after this mutation succeeds. */
	invalidatesTags?: readonly string[];
}
export interface CsrfProvider {
	mode: "cached-with-retry" | "fresh" | "cookie";
	getToken: () => string | null | Promise<string | null>;
}
/** A mutation that has settled, after any internal CSRF, 401 or rate-limit retry. */
export type OperationSettledEvent =
	| { operation: OperationDescriptor; ok: true; value: unknown }
	/** `error` is what the caller receives, after `mapError`. */
	| { operation: OperationDescriptor; ok: false; error: unknown };
export interface ApiTransportOptions extends HttpClientOptions {
	apiVersion?: string;
	csrf?: CsrfProvider;
	onRateLimit?: (event: { error: UnderlayHttpError; operation: OperationDescriptor }) => void;
	rateLimitRetry?: { maxRetries: number; maxRetryAfterSeconds: number };
	/**
	 * Transforms every error leaving `execute`. `operation` is the descriptor of the failing
	 * call (with its resolved path), so one mapper can serve every generated domain.
	 */
	mapError?: (error: unknown, operation: OperationDescriptor) => unknown;
	/**
	 * Observes each settled non-GET call once, whether it resolved or rejected. `value` is
	 * the unwrapped result the caller receives. The hook cannot change the outcome: its own
	 * throw or rejection is ignored.
	 */
	onWriteSettled?: (event: OperationSettledEvent) => void | Promise<void>;
	/** Optional instance-scoped response cache; operations still opt in individually. */
	cache?: ResponseCache;
}

function normalizeCachePolicy(value: boolean | CachePolicy | undefined): CachePolicy | null {
	if (value === undefined) return null;
	if (typeof value === "boolean") return { enabled: value };
	return { ...value, enabled: value.enabled ?? true };
}

function mergeCachePolicy(
	base: CachePolicy | null,
	override: CachePolicy | null,
): CachePolicy | null {
	if (!override) return base;
	if (override.enabled === false) return null;
	const merged: CachePolicy = { ...(base ?? {}), ...override, enabled: true };
	const tags = [...(base?.tags ?? []), ...(override.tags ?? [])];
	if (tags.length > 0) merged.tags = [...new Set(tags)];
	return merged;
}

function resolveReadCachePolicy(
	operation: OperationDescriptor,
	call: CallOptions,
): CachePolicy | null {
	const base = normalizeCachePolicy(operation.cache);
	const override = normalizeCachePolicy(call.cache);
	if (override) return mergeCachePolicy(base, override);
	if (!base || base.enabled === false) return null;
	return base;
}

function hasNoStoreDirective(headers: Headers): boolean {
	const raw = headers.get("cache-control");
	if (!raw) return false;
	return raw.split(",").some((part) => {
		const name = part.trim().split("=", 1)[0]?.trim().toLowerCase();
		return name === "no-store";
	});
}

function resolveTransportSession(options: ApiTransportOptions): SessionCoordinator<any> | null {
	if (options.auth === false || options.session === false) return null;
	if (options.session) return options.session;
	if (options.auth) return null;
	return getSessionCoordinator(options.baseUrl);
}

export function createApiTransport(options: ApiTransportOptions) {
	if (options.cache) {
		const session = resolveTransportSession(options);
		if (session) options.cache.bindSession(session);
	}
	let token: string | null = null;
	let inFlight: Promise<string | null> | null = null;
	let generation = 0;
	const clear = () => {
		token = null;
		generation++;
		inFlight = null;
	};
	let csrfOwner: { session: SessionCoordinator<any> | null; generation: number | null } | undefined;
	function syncCsrfOwner() {
		const session = resolveTransportSession(options);
		const generation = session?.getSessionGeneration() ?? null;
		if (!csrfOwner || csrfOwner.session !== session || csrfOwner.generation !== generation) {
			clear();
			csrfOwner = { session, generation };
		}
		return csrfOwner;
	}
	async function csrfToken(mode: CsrfProvider["mode"]): Promise<string | null> {
		const provider = options.csrf;
		if (!provider) return null;
		if (mode === "cached-with-retry" && token !== null) return token;
		if (!inFlight) {
			const started = generation;
			const flight = Promise.resolve()
				.then(() => provider.getToken())
				.then((value) => {
					syncCsrfOwner();
					if (started === generation && mode === "cached-with-retry") token = value;
					return value;
				})
				.finally(() => {
					if (inFlight === flight) inFlight = null;
				});
			inFlight = flight;
		}
		return await inFlight;
	}
	async function run<T>(
		operation: OperationDescriptor,
		body: unknown,
		call: CallOptions,
	): Promise<T> {
		const owner = syncCsrfOwner();
		const path = resolveRequestUrl(operation.path, options.baseUrl).href;
		const anonymous = operation.auth === "none";
		const assertSession = () => {
			if (!anonymous && syncCsrfOwner() !== owner) throw sessionChangedError();
		};
		const credentials = anonymous
			? "omit"
			: (call.credentials ?? operation.credentials ?? options.credentials ?? "include");
		const baseHeaders = new Headers(options.defaultHeaders);
		new Headers(call.headers).forEach((value, key) => baseHeaders.set(key, value));
		if (anonymous) {
			baseHeaders.delete("authorization");
			baseHeaders.delete("cookie");
			baseHeaders.delete("x-csrf-token");
		} else if (credentials === "omit") {
			baseHeaders.delete("cookie");
		}
		if (options.apiVersion) baseHeaders.set("X-Api-Version", options.apiVersion);
		if (call.requestId) baseHeaders.set("X-Request-Id", call.requestId);
		if (call.ifMatch) baseHeaders.set("If-Match", call.ifMatch);
		if (call.ifNoneMatch) baseHeaders.set("If-None-Match", call.ifNoneMatch);
		if (call.idempotencyKey) baseHeaders.set("Idempotency-Key", call.idempotencyKey);
		if (!anonymous && call.accessToken)
			baseHeaders.set("Authorization", `Bearer ${call.accessToken}`);
		const mode = operation.csrf === false ? false : (operation.csrf ?? options.csrf?.mode);
		const csrfMode = !anonymous && operation.method !== "GET" && options.csrf ? mode : false;

		async function applyCsrf(headers: Headers): Promise<void> {
			if (!csrfMode) return;
			let value: string | null;
			try {
				value = await csrfToken(csrfMode);
			} finally {
				assertSession();
			}
			if (value) headers.set("x-csrf-token", value);
			else headers.delete("x-csrf-token");
		}

		const client = createHttpClientInternal(
			{
				...options,
				retryStatuses: options.retryStatuses?.filter((status) => status !== 429 && status !== 401),
				onUnauthorized: () => {
					if (syncCsrfOwner() === owner) clear();
					options.onUnauthorized?.();
				},
				fetch: call.fetch ?? options.fetch,
				credentials,
				session: anonymous || call.accessToken !== undefined ? false : (owner.session ?? false),
				auth: anonymous || call.accessToken !== undefined ? false : options.auth,
				defaultHeaders: undefined,
			},
			{
				assertSession,
				prepareUnauthorizedRetry: csrfMode
					? async (headers) => {
							assertSession();
							// Another call may have cached a token while renewal was pending.
							clear();
							const renewedHeaders = new Headers(headers);
							await applyCsrf(renewedHeaders);
							return Object.fromEntries(renewedHeaders.entries());
						}
					: undefined,
			},
		);

		async function send<U>(revalidateWith?: string): Promise<HttpResponse<U>> {
			const headers = new Headers(baseHeaders);
			if (revalidateWith && !headers.has("if-none-match")) {
				headers.set("If-None-Match", revalidateWith);
			}
			const acceptNotModified = Boolean(revalidateWith);
			let csrfRetried = false;
			let rateRetries = 0;
			while (true) {
				assertSession();
				if (csrfMode) await applyCsrf(headers);
				try {
					const requestOptions = acceptNotModified
						? { signal: call.signal, acceptedStatuses: [304] }
						: { signal: call.signal };
					const response = await client.requestWithMeta<U>(
						{
							method: operation.method,
							path,
							body,
							headers: Object.fromEntries(headers.entries()),
						},
						requestOptions,
					);
					return response;
				} catch (error) {
					if (error instanceof UnderlayHttpError && error.status === 401) {
						assertSession();
						options.cache?.clear();
					}
					if (csrfMode && !csrfRetried && isCsrfInvalidError(error)) {
						assertSession();
						csrfRetried = true;
						clear();
						continue;
					}
					if (isRateLimitedError(error)) {
						options.onRateLimit?.({ error, operation });
						const policy = options.rateLimitRetry;
						if (
							operation.method === "GET" &&
							policy &&
							rateRetries < policy.maxRetries &&
							error.retryAfter !== undefined &&
							error.retryAfter <= policy.maxRetryAfterSeconds
						) {
							assertSession();
							rateRetries++;
							await new Promise<void>((resolve, reject) => {
								if (call.signal?.aborted) {
									reject(call.signal.reason);
									return;
								}
								const abort = () => {
									clearTimeout(timer);
									reject(call.signal?.reason);
								};
								const timer = setTimeout(() => {
									call.signal?.removeEventListener("abort", abort);
									resolve();
								}, error.retryAfter! * 1000);
								call.signal?.addEventListener("abort", abort, { once: true });
							});
							continue;
						}
					}
					throw error;
				}
			}
		}

		try {
			if (operation.method === "GET" && options.cache) {
				const policy = resolveReadCachePolicy(operation, call);
				const requestNoStore = hasNoStoreDirective(baseHeaders);
				const explicitCallAuth =
					!anonymous &&
					(call.accessToken !== undefined ||
						hasHeader(call.headers ?? {}, "authorization") ||
						hasHeader(call.headers ?? {}, "cookie"));
				const explicitConditional =
					call.ifNoneMatch !== undefined ||
					hasHeader(call.headers ?? {}, "if-none-match") ||
					hasHeader(options.defaultHeaders ?? {}, "if-none-match");
				// Cancellation is per caller, so cancellable calls do not share a
				// single-flight flight that another caller's abort could reject.
				const cancellable = call.signal !== undefined;
				if (
					policy &&
					!requestNoStore &&
					!explicitCallAuth &&
					!explicitConditional &&
					!cancellable
				) {
					const key = policy.key ?? operation.path;
					const partition = `transport:${options.baseUrl}:${anonymous ? "anonymous" : "authenticated"}:${credentials}`;
					return await options.cache.run<T>(
						key,
						async (context) => {
							const response = await send<T>(context.ifNoneMatch);
							return {
								status: response.status,
								headers: response.headers,
								body: response.body as T,
							};
						},
						{ ...policy, partition },
					);
				}
			}

			const response = await send<T>();
			if (operation.method !== "GET" && options.cache) {
				const tags = [
					...new Set([...(operation.invalidatesTags ?? []), ...(call.invalidatesTags ?? [])]),
				];
				if (tags.length > 0) options.cache.invalidateTags(tags);
			}
			return response.body as T;
		} catch (error) {
			throw options.mapError ? options.mapError(error, operation) : error;
		}
	}
	function notifySettled(event: OperationSettledEvent): void {
		try {
			// A hook failure must not turn a settled write into a different outcome.
			Promise.resolve(options.onWriteSettled?.(event)).catch(() => {});
		} catch {
			// Ignored for the same reason.
		}
	}
	async function execute<T>(
		operation: OperationDescriptor,
		body?: unknown,
		call: CallOptions = {},
	): Promise<T> {
		if (!options.onWriteSettled || operation.method === "GET") return run<T>(operation, body, call);
		let value: T;
		try {
			value = await run<T>(operation, body, call);
		} catch (error) {
			notifySettled({ operation, ok: false, error });
			throw error;
		}
		notifySettled({ operation, ok: true, value });
		return value;
	}
	return { execute };
}
