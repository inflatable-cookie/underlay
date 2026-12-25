import { createHttpClient, type HttpClientOptions, type HttpMethod } from "./http.js";
import { UnderlayHttpError, isRateLimitedError } from "./errors.js";
import { isCsrfInvalidError } from "./refresh-errors.js";

export interface OperationDescriptor {
	method: HttpMethod;
	path: string;
	auth: "required" | "optional" | "none";
	credentials?: RequestCredentials;
	csrf?: "cached-with-retry" | "fresh" | "cookie" | false;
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
}
export interface CsrfProvider {
	mode: "cached-with-retry" | "fresh" | "cookie";
	getToken: () => string | null | Promise<string | null>;
}
export interface ApiTransportOptions extends HttpClientOptions {
	apiVersion?: string;
	csrf?: CsrfProvider;
	onRateLimit?: (event: { error: UnderlayHttpError; operation: OperationDescriptor }) => void;
	rateLimitRetry?: { maxRetries: number; maxRetryAfterSeconds: number };
	mapError?: (error: unknown) => unknown;
}
export function createApiTransport(options: ApiTransportOptions) {
	let token: string | null = null;
	let inFlight: Promise<string | null> | null = null;
	let generation = 0;
	const clear = () => {
		token = null;
		generation++;
		inFlight = null;
	};
	async function csrfToken(mode: CsrfProvider["mode"]): Promise<string | null> {
		const provider = options.csrf;
		if (!provider) return null;
		if (mode === "cached-with-retry" && token !== null) return token;
		if (mode === "cookie") return await provider.getToken();
		if (!inFlight) {
			const started = generation;
			const flight = Promise.resolve()
				.then(() => provider.getToken())
				.then((value) => {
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
	async function execute<T>(
		operation: OperationDescriptor,
		body?: unknown,
		call: CallOptions = {},
	): Promise<T> {
		if (new URL(operation.path, options.baseUrl).origin !== new URL(options.baseUrl).origin)
			throw new Error("Operation URL must use the transport origin");
		const credentials =
			operation.auth === "none"
				? "omit"
				: (call.credentials ?? operation.credentials ?? options.credentials ?? "include");
		const anonymous = credentials === "omit" || operation.auth === "none";
		const headers = new Headers(call.headers);
		if (anonymous) {
			headers.delete("authorization");
			headers.delete("x-csrf-token");
		}
		if (options.apiVersion) headers.set("X-Api-Version", options.apiVersion);
		if (call.requestId) headers.set("X-Request-Id", call.requestId);
		if (call.ifMatch) headers.set("If-Match", call.ifMatch);
		if (call.ifNoneMatch) headers.set("If-None-Match", call.ifNoneMatch);
		if (call.idempotencyKey) headers.set("Idempotency-Key", call.idempotencyKey);
		if (!anonymous && call.accessToken) headers.set("Authorization", `Bearer ${call.accessToken}`);
		const client = createHttpClient({
			...options,
			retryStatuses: options.retryStatuses?.filter((status) => status !== 429),
			onUnauthorized: () => {
				clear();
				options.onUnauthorized?.();
			},
			fetch: call.fetch ?? options.fetch,
			credentials,
			session: anonymous || call.accessToken !== undefined ? false : options.session,
			auth: anonymous || call.accessToken !== undefined ? false : options.auth,
			defaultHeaders: anonymous ? undefined : options.defaultHeaders,
		});
		const mode = operation.csrf === false ? false : (operation.csrf ?? options.csrf?.mode);
		const needsCsrf = !anonymous && operation.method !== "GET" && mode && options.csrf;
		let csrfRetried = false;
		let rateRetries = 0;
		try {
			while (true) {
				if (needsCsrf) {
					const value = await csrfToken(mode);
					if (value) headers.set("x-csrf-token", value);
					else headers.delete("x-csrf-token");
				}
				try {
					const response = await client.requestWithMeta<T>(
						{
							method: operation.method,
							path: operation.path,
							body,
							headers: Object.fromEntries(headers.entries()),
						},
						{ signal: call.signal },
					);
					return response.body as T;
				} catch (error) {
					if (error instanceof UnderlayHttpError && error.status === 401) clear();
					if (
						needsCsrf &&
						mode === "cached-with-retry" &&
						!csrfRetried &&
						isCsrfInvalidError(error)
					) {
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
		} catch (error) {
			throw options.mapError ? options.mapError(error) : error;
		}
	}
	return { execute };
}
