import { createHttpClientInternal } from "./http-client.js";
import type { HttpClient, HttpClientOptions } from "./http-types.js";

export type {
	HttpAuthOptions,
	HttpClient,
	HttpClientOptions,
	HttpMethod,
	HttpRequest,
	HttpRequestOptions,
	HttpResponse,
	RefreshContext,
	RefreshResult,
	TokenStore,
} from "./http-types.js";
export { MemoryTokenStore } from "./http-token-store.js";
export {
	isAuthTokenInvalidError,
	isCsrfInvalidError,
	isRefreshRateLimitedError,
	isRefreshRevokedError,
	isTransientRefreshError,
} from "./refresh-errors.js";

export function createHttpClient(options: HttpClientOptions): HttpClient {
	return createHttpClientInternal(options);
}
