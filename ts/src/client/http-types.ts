import type { SessionCoordinator } from "./session.js";

export type HttpMethod = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

export interface TokenStore {
	getAccessToken(): string | null | Promise<string | null>;
	setAccessToken(token: string | null): void | Promise<void>;

	getRefreshToken(): string | null | Promise<string | null>;
	setRefreshToken(token: string | null): void | Promise<void>;

	clear(): void | Promise<void>;
}

export interface HttpClientOptions {
	baseUrl: string;
	defaultHeaders?: Record<string, string>;
	fetch?: typeof globalThis.fetch;
	/**
	 * Legacy per-client auth seam. `false` opts out of auth entirely (for public
	 * and auth endpoints so a refresh cannot call itself).
	 */
	auth?: HttpAuthOptions | false;
	/**
	 * Explicit session coordinator for this client (e.g. per-request on the
	 * server, or for a base URL outside the bound origins), or `false` to opt
	 * out of the app-wide browser coordinator for public and auth endpoints.
	 * When omitted in a browser, the configured app-wide coordinator is used
	 * only when `baseUrl` matches one of its bound origins.
	 */
	session?: SessionCoordinator<any> | false;
	timeoutMs?: number;
	/**
	 * Optional per-method timeout policy, resolved for each request.
	 *
	 * A positive finite number sets that method's per-attempt timeout in
	 * milliseconds. `null` disables the per-attempt client timeout for that
	 * method; a caller-supplied `AbortSignal` still cancels the request.
	 * `undefined` (and omitting the policy entirely) falls back to
	 * `timeoutMs` for every method.
	 */
	timeoutForMethod?: (method: HttpMethod) => number | null | undefined;
	maxRetries?: number;
	retryStatuses?: number[];
	debug?: boolean;
	credentials?: RequestCredentials;
	/** Called when an HTTP response is unauthorized, before any session refresh. */
	onUnauthorized?: () => void;
}

export interface HttpAuthOptions {
	tokenStore?: TokenStore;

	getAccessToken?: () => string | null | Promise<string | null>;
	setAccessToken?: (token: string | null) => void | Promise<void>;

	getRefreshToken?: () => string | null | Promise<string | null>;
	setRefreshToken?: (token: string | null) => void | Promise<void>;

	refresh?: (ctx: RefreshContext) => Promise<RefreshResult>;
}

export interface RefreshContext {
	rawRequest<T>(req: HttpRequest): Promise<T>;
	rawRequestWithMeta?: <T>(
		req: HttpRequest,
		options?: HttpRequestOptions,
	) => Promise<HttpResponse<T>>;
	tokenStore?: TokenStore;

	getRefreshToken(): Promise<string | null>;
	setAccessToken(token: string | null): Promise<void>;
	setRefreshToken(token: string | null): Promise<void>;
}

export interface RefreshResult {
	success: boolean;
	accessToken?: string | null;
	refreshToken?: string | null;
}

export interface HttpRequest {
	method: HttpMethod;
	path: string;
	headers?: Record<string, string>;
	body?: unknown;
}

export interface HttpResponse<T> {
	status: number;
	headers: Record<string, string>;
	body: T | null;
}

export interface HttpRequestOptions {
	acceptedStatuses?: number[];
	signal?: AbortSignal;
}

export interface HttpClient {
	request<T>(req: HttpRequest): Promise<T>;
	requestWithMeta<T>(req: HttpRequest, options?: HttpRequestOptions): Promise<HttpResponse<T>>;
	get<T>(path: string, headers?: Record<string, string>): Promise<T>;
	getWithMeta<T>(
		path: string,
		headers?: Record<string, string>,
		options?: HttpRequestOptions,
	): Promise<HttpResponse<T>>;
	post<T>(path: string, body?: unknown, headers?: Record<string, string>): Promise<T>;
	put<T>(path: string, body?: unknown, headers?: Record<string, string>): Promise<T>;
	patch<T>(path: string, body?: unknown, headers?: Record<string, string>): Promise<T>;
	delete<T>(path: string, headers?: Record<string, string>): Promise<T>;
}
