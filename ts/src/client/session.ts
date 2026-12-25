import { UnderlayHttpError } from "./errors";
import {
	isAuthTokenInvalidError,
	isCsrfInvalidError,
	isRefreshRateLimitedError,
	isTransientRefreshError,
} from "./refresh-errors";

export {
	isAuthTokenInvalidError,
	isCsrfInvalidError,
	isRefreshRateLimitedError,
	isRefreshRevokedError,
	isTransientRefreshError,
} from "./refresh-errors";

/** Where the refresh token is carried. Browser apps normally use httpOnly cookies. */
export type RefreshTokenTransport = "cookie" | "body";

/** How the last refresh ended when it did not succeed. */
export type RefreshFailureKind = "revoked" | "transient";

/** Token payload accepted by a session coordinator. App response types can be adapted with `extractTokens`. */
export interface SessionTokens {
	accessToken: string;
	refreshToken?: string | null;
	/**
	 * Stable identifier for the authenticated session (for example the server's
	 * `session_id`). Kept across same-session refreshes; a different id returned
	 * on refresh signals that another tab replaced the session.
	 */
	sessionId?: string | null;
	/** Access-token lifetime in seconds. */
	expiresIn?: number | null;
	/** Absolute expiry in epoch milliseconds. Takes precedence over `expiresIn`. */
	expiresAt?: number | null;
}

/** Framework-free coordinator state. User and app session types stay in the app. */
export interface SessionState {
	accessToken: string | null;
	/** Only retained in body-token mode; cookie mode keeps the refresh token out of JavaScript. */
	refreshToken: string | null;
	/** Stable session identifier, when supplied by the app. */
	sessionId: string | null;
	/** Access-token expiry in epoch milliseconds. */
	expiresAt: number | null;
	refreshing: boolean;
	refreshFailure: RefreshFailureKind | null;
	/** True when the last temporary refresh failure was a 429 rate limit. */
	rateLimited: boolean;
}

export interface SessionRefreshContext {
	accessToken: string | null;
	/** Body-mode refresh token. Null in cookie mode, where the browser sends the httpOnly cookie. */
	refreshToken: string | null;
	transport: RefreshTokenTransport;
}

export type SessionRefreshOutcome<TResult = SessionTokens> =
	| {
			status: "success";
			result: TResult;
			tokens: SessionTokens;
			accessToken: string;
			state: SessionState;
	  }
	| {
			status: "replaced";
			previousSessionId: string;
			sessionId: string;
			result: TResult;
			tokens: SessionTokens;
			accessToken: string;
			state: SessionState;
	  }
	| {
			status: "temporary";
			error: unknown;
			rateLimited: boolean;
			state: SessionState;
	  }
	| { status: "revoked"; error: unknown; state: SessionState }
	| { status: "stale"; state: SessionState };

export type SessionRefreshOperation<TResult = SessionTokens> = (
	context: SessionRefreshContext,
) => Promise<TResult>;

export interface SessionLogoutEvent {
	reason: "logout" | "revoked";
	error?: unknown;
}

export interface SessionReplacedEvent<TResult = SessionTokens> {
	previousSessionId: string;
	sessionId: string;
	result: TResult;
	tokens: SessionTokens;
}

export interface SessionCoordinatorBindingOptions {
	/**
	 * API origins this browser-wide coordinator serves. Each entry is parsed with
	 * `new URL()` and compared by `.origin`. Must be a non-empty list of valid
	 * `http:`/`https:` URLs.
	 */
	origins: readonly string[];
}

export interface SessionCoordinatorOptions<TResult = SessionTokens> {
	/**
	 * App-owned refresh request. It owns its route, fetch, and payload types;
	 * return the app session shape and adapt it with `extractTokens`.
	 */
	refresh?: SessionRefreshOperation<TResult>;
	/**
	 * Extract tokens and expiry from the app-shaped login/refresh result.
	 * Defaults to treating the result itself as `SessionTokens`.
	 */
	extractTokens?: (result: TResult) => SessionTokens;
	/** Defaults to `"cookie"`. */
	transport?: RefreshTokenTransport;
	/** Web Locks name, shared by every client on the app's origin. Defaults to `"underlay-auth-refresh"`. */
	lockName?: string;
	/**
	 * Maximum time in milliseconds to wait for the Web Lock before refreshing
	 * without it. Must be a finite number in `[0, 2_147_483_647]`. Does not cut
	 * short a refresh that has started. Defaults to `10_000` (10 seconds).
	 */
	lockWaitTimeoutMs?: number;
	/** Seconds before expiry to refresh proactively. Defaults to 60. */
	refreshBufferSeconds?: number;
	/** Fallback access-token lifetime when the result carries no expiry. Defaults to 900. */
	defaultExpiresInSeconds?: number;
	/** Called when a known session ends through explicit logout or a revoked refresh. */
	onLogout?: (event: SessionLogoutEvent) => void;
	/**
	 * Called when a refresh returns a different `sessionId` from the known
	 * session. Errors thrown by this callback are caught so the `replaced`
	 * outcome and new session state are preserved.
	 */
	onSessionReplaced?: (event: SessionReplacedEvent<TResult>) => void;
	/** Clock injection for tests. Defaults to `Date.now`. */
	now?: () => number;
}

export interface SessionCoordinator<TResult = SessionTokens> {
	readonly transport: RefreshTokenTransport;
	readonly lockName: string;
	/** True when a default refresh callback was configured for HTTP-client auto-refresh. */
	readonly canRefresh: boolean;

	getState(): SessionState;
	subscribe(listener: (state: SessionState) => void): () => void;

	/** Current access token, even if expired. Prefer `getTokenProvider` for requests. */
	getAccessToken(): string | null;
	/** Current body-mode refresh token, or null in cookie mode. */
	getRefreshToken(): string | null;
	/** Current stable session id, or null when unknown/signed out. */
	getSessionId(): string | null;
	getExpiresAt(): number | null;
	/** Monotonic session identity used to reject work from an ended/replaced session. */
	getSessionGeneration(): number;
	isExpired(bufferSeconds?: number): boolean;
	isAuthenticated(): boolean;

	/**
	 * Run any app-owned sign-in callback (password login, registration, 2FA,
	 * passkey) and take its session on success. A failed callback leaves the
	 * current session or a pending logout untouched.
	 */
	login(operation: () => Promise<TResult>): Promise<TResult>;
	/** Take an already-completed app login/registration/2FA result. */
	setSession(result: TResult): void;

	/**
	 * End the local session. The optional callback performs the app's logout
	 * request with the token context captured before the session is cleared.
	 * Request errors are ignored; local state still ends when the request settles.
	 */
	logout(request?: (context: SessionRefreshContext) => Promise<unknown>): Promise<void>;

	/**
	 * Run one shared refresh across callers and tabs. Concurrent calls join the
	 * same promise. A late success, refusal, or temporary failure after login or
	 * logout resolves `stale` and does not touch the new state.
	 */
	refresh(
		operation?: SessionRefreshOperation<TResult>,
		options?: { suppressLogoutCallback?: boolean },
	): Promise<SessionRefreshOutcome<TResult>>;

	/**
	 * Run a request that gives this same session new tokens, such as raising it. It
	 * takes turns with refreshes in every tab, because both replace the refresh
	 * cookie. The operation gets the access token to send, and resolves to `null`
	 * if the session stayed as it was. A 401 refreshes and tries once more. Any
	 * other refusal is thrown and leaves the session alone. Throws
	 * `session_changed` if the session ended or was replaced meanwhile.
	 */
	renew(operation: (accessToken: string) => Promise<TResult | null>): Promise<void>;

	/** Restore on startup via refresh without calling `onLogout` on refusal. */
	initialize(operation?: SessionRefreshOperation<TResult>): Promise<SessionRefreshOutcome<TResult>>;

	/** Expiry-aware provider for HTTP clients. Returns null during logout or with no known session. */
	getTokenProvider(): () => Promise<string | null>;
}

const STALE = Symbol("underlay.session.stale");
const DEFAULT_LOCK_NAME = "underlay-auth-refresh";
const DEFAULT_LOCK_WAIT_TIMEOUT_MS = 10_000;
const MAX_LOCK_WAIT_TIMEOUT_MS = 2_147_483_647;

type LockedResult<T> = { kind: "stale" } | { kind: "value"; value: T };

function cloneState(state: SessionState): SessionState {
	return { ...state };
}

function normalizeSessionId(sessionId: string | null | undefined): string | null {
	return typeof sessionId === "string" && sessionId !== "" ? sessionId : null;
}

function parseHttpOrigin(raw: string): string | null {
	if (typeof raw !== "string" || raw.trim() === "") return null;
	try {
		const parsed = new URL(raw);
		if (parsed.origin === "null") return null;
		if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
		return parsed.origin;
	} catch {
		return null;
	}
}

function parseBindingOrigins(options: SessionCoordinatorBindingOptions | undefined): Set<string> {
	if (!options || !Array.isArray(options.origins) || options.origins.length === 0) {
		throw new Error("configureSessionCoordinator() requires a non-empty origins list.");
	}
	const origins = new Set<string>();
	for (const entry of options.origins) {
		const origin = parseHttpOrigin(entry);
		if (origin === null) {
			throw new Error(`Invalid session coordinator origin: ${String(entry)}`);
		}
		origins.add(origin);
	}
	return origins;
}

function runWithLock<T>(
	lockName: string,
	controller: AbortController | undefined,
	lockWaitTimeoutMs: number,
	operation: () => Promise<T>,
	isGone: () => boolean,
): Promise<LockedResult<T>> {
	if (isGone()) return Promise.resolve({ kind: "stale" });

	const locks =
		typeof navigator === "undefined"
			? undefined
			: (navigator as Navigator & { locks?: LockManager }).locks;

	if (!locks || typeof locks.request !== "function") {
		return Promise.resolve()
			.then(operation)
			.then((value) => {
				if (isGone()) return { kind: "stale" as const };
				return { kind: "value" as const, value };
			});
	}

	return new Promise<LockedResult<T>>((resolve, reject) => {
		let runState: "waiting" | "locked" | "unlocked" | "gone" = "waiting";
		let settled = false;
		const lockController =
			typeof AbortController === "undefined" ? undefined : new AbortController();
		let waitTimer: ReturnType<typeof setTimeout> | undefined;

		const clearWaitTimer = () => {
			if (waitTimer !== undefined) {
				clearTimeout(waitTimer);
				waitTimer = undefined;
			}
		};

		const cleanup = () => {
			clearWaitTimer();
			controller?.signal.removeEventListener("abort", onGenerationAbort);
		};

		const settleValue = (value: T | typeof STALE) => {
			if (settled) return;
			settled = true;
			cleanup();
			if (value === STALE || isGone()) {
				resolve({ kind: "stale" });
			} else {
				resolve({ kind: "value", value });
			}
		};

		const settleError = (error: unknown) => {
			if (settled) return;
			settled = true;
			cleanup();
			if (isGone()) {
				resolve({ kind: "stale" });
			} else {
				reject(error);
			}
		};

		const startUnlocked = () => {
			if (runState !== "waiting") return;
			if (isGone()) {
				runState = "gone";
				cleanup();
				lockController?.abort();
				settleValue(STALE);
				return;
			}
			// Cancel the pending lock wait without marking the session stale so
			// another tab eventually releasing the lock will not run a duplicate
			// refresh. Keep the generation abort listener active until settled.
			runState = "unlocked";
			clearWaitTimer();
			lockController?.abort();
			Promise.resolve().then(operation).then(settleValue, settleError);
		};

		const onGenerationAbort = () => {
			cleanup();
			if (runState === "waiting") runState = "gone";
			lockController?.abort();
			settleValue(STALE);
		};

		if (controller) {
			if (controller.signal.aborted) {
				onGenerationAbort();
				return;
			}
			controller.signal.addEventListener("abort", onGenerationAbort, { once: true });
		}

		waitTimer = setTimeout(startUnlocked, lockWaitTimeoutMs);

		const invoke = async (): Promise<T | typeof STALE> => {
			if (runState !== "waiting" || isGone()) return STALE;
			runState = "locked";
			clearWaitTimer();
			return await operation();
		};

		let lockPromise: Promise<T | typeof STALE>;
		try {
			lockPromise = lockController
				? (locks.request(lockName, { signal: lockController.signal }, invoke) as Promise<
						T | typeof STALE
					>)
				: (locks.request(lockName, invoke) as Promise<T | typeof STALE>);
		} catch {
			startUnlocked();
			return;
		}

		lockPromise.then(
			(value) => {
				if (runState === "locked") settleValue(value);
			},
			(error) => {
				if (runState === "locked") {
					settleError(error);
				} else if (runState === "waiting") {
					startUnlocked();
				}
			},
		);
	});
}

/**
 * Create a framework-free session coordinator that owns the access token and
 * its expiry, one shared refresh per page, cross-tab turn-taking with Web
 * Locks, one retry on `auth.token_invalid`, and success/temporary/revoked/stale
 * refresh outcomes. App login, registration, 2FA, routes, and user types stay
 * in callbacks owned by the app.
 */
export function createSessionCoordinator<TResult = SessionTokens>(
	options: SessionCoordinatorOptions<TResult> = {},
): SessionCoordinator<TResult> {
	const transport = options.transport ?? "cookie";
	const lockName = options.lockName ?? DEFAULT_LOCK_NAME;
	const lockWaitTimeoutMs = options.lockWaitTimeoutMs ?? DEFAULT_LOCK_WAIT_TIMEOUT_MS;
	if (
		!Number.isFinite(lockWaitTimeoutMs) ||
		lockWaitTimeoutMs < 0 ||
		lockWaitTimeoutMs > MAX_LOCK_WAIT_TIMEOUT_MS
	) {
		throw new RangeError(
			`lockWaitTimeoutMs must be a finite number between 0 and ${MAX_LOCK_WAIT_TIMEOUT_MS}`,
		);
	}
	const refreshBufferSeconds = options.refreshBufferSeconds ?? 60;
	const defaultExpiresInSeconds = options.defaultExpiresInSeconds ?? 900;
	const now = options.now ?? (() => Date.now());
	const extractTokens =
		options.extractTokens ?? ((result: TResult) => result as unknown as SessionTokens);

	let state: SessionState = {
		accessToken: null,
		refreshToken: null,
		sessionId: null,
		expiresAt: null,
		refreshing: false,
		refreshFailure: null,
		rateLimited: false,
	};
	const listeners = new Set<(next: SessionState) => void>();

	let sessionGeneration = 0;
	let revokedSessionId: string | null = null;
	let activeLogoutGeneration: number | null = null;
	let refreshPromise: Promise<SessionRefreshOutcome<TResult>> | null = null;
	const lockWaitControllers = new Set<AbortController>();

	function getState(): SessionState {
		return cloneState(state);
	}

	function notify(): void {
		const snapshot = getState();
		for (const listener of listeners) listener(snapshot);
	}

	function updateState(patch: Partial<SessionState>): void {
		state = { ...state, ...patch };
		notify();
	}

	function abortLockWaiters(): void {
		for (const controller of lockWaitControllers) controller.abort();
		lockWaitControllers.clear();
	}

	function bumpGeneration(): number {
		sessionGeneration += 1;
		abortLockWaiters();
		refreshPromise = null;
		return sessionGeneration;
	}

	function hasKnownSession(): boolean {
		return state.accessToken !== null || (transport === "body" && state.refreshToken !== null);
	}

	function isExpired(bufferSeconds = 0): boolean {
		if (state.accessToken === null || state.expiresAt === null) return true;
		return now() >= state.expiresAt - bufferSeconds * 1000;
	}

	function tokensFromResult(result: TResult): SessionTokens {
		const tokens = extractTokens(result);
		if (typeof tokens?.accessToken !== "string" || tokens.accessToken === "") {
			throw new Error("Session result has no access token");
		}
		return tokens;
	}

	function tokensToState(
		tokens: SessionTokens,
		preserveMissingRefreshToken: boolean,
	): {
		accessToken: string;
		refreshToken: string | null;
		sessionId: string | null;
		expiresAt: number;
	} {
		const timestamp = now();
		const expiresAt =
			typeof tokens.expiresAt === "number"
				? tokens.expiresAt
				: typeof tokens.expiresIn === "number"
					? timestamp + tokens.expiresIn * 1000
					: timestamp + defaultExpiresInSeconds * 1000;
		const refreshToken =
			transport === "body"
				? tokens.refreshToken !== undefined
					? tokens.refreshToken
					: preserveMissingRefreshToken
						? state.refreshToken
						: null
				: null;
		const incomingSessionId = normalizeSessionId(tokens.sessionId);
		const sessionId =
			incomingSessionId !== null
				? incomingSessionId
				: preserveMissingRefreshToken
					? state.sessionId
					: null;
		return { accessToken: tokens.accessToken, refreshToken, sessionId, expiresAt };
	}

	function setSession(result: TResult): void {
		const tokens = tokensFromResult(result);
		const next = tokensToState(tokens, false);
		revokedSessionId = null;
		bumpGeneration();
		activeLogoutGeneration = null;
		state = {
			...state,
			...next,
			refreshing: false,
			refreshFailure: null,
			rateLimited: false,
		};
		notify();
	}

	async function login(operation: () => Promise<TResult>): Promise<TResult> {
		const result = await operation();
		setSession(result);
		return result;
	}

	async function logout(
		request?: (context: SessionRefreshContext) => Promise<unknown>,
	): Promise<void> {
		revokedSessionId = null;
		const logoutGeneration = bumpGeneration();
		activeLogoutGeneration = logoutGeneration;
		const context: SessionRefreshContext = {
			accessToken: state.accessToken,
			refreshToken: transport === "body" ? state.refreshToken : null,
			transport,
		};
		updateState({ refreshing: false });

		try {
			await request?.(context);
		} catch {
			// Local logout still completes when the server request fails.
		}

		if (sessionGeneration !== logoutGeneration) return;

		activeLogoutGeneration = null;
		state = {
			accessToken: null,
			refreshToken: null,
			sessionId: null,
			expiresAt: null,
			refreshing: false,
			refreshFailure: null,
			rateLimited: false,
		};
		notify();
		options.onLogout?.({ reason: "logout" });
	}

	function startRefresh(
		operation: SessionRefreshOperation<TResult> | undefined,
		triggerLogoutCallback: boolean,
	): Promise<SessionRefreshOutcome<TResult>> {
		if (activeLogoutGeneration !== null) {
			return Promise.resolve({ status: "stale", state: getState() });
		}
		if (refreshPromise !== null) return refreshPromise;

		const generation = sessionGeneration;
		const controller = typeof AbortController === "undefined" ? undefined : new AbortController();
		if (controller) lockWaitControllers.add(controller);
		const hadKnownSession = hasKnownSession();

		updateState({ refreshing: true });

		let pending!: Promise<SessionRefreshOutcome<TResult>>;
		// Start on a microtask so a synchronous failure (for example, a missing
		// refresh handler) runs its finally after pending is cached, never leaving a
		// settled failure permanently in refreshPromise.
		pending = Promise.resolve().then(async (): Promise<SessionRefreshOutcome<TResult>> => {
			let replacedEvent: SessionReplacedEvent<TResult> | null = null;
			let outcome: SessionRefreshOutcome<TResult>;

			try {
				const refreshOperation = operation ?? options.refresh;
				if (!refreshOperation) {
					throw new Error("No refresh handler configured");
				}

				const locked = await runWithLock(
					lockName,
					controller,
					lockWaitTimeoutMs,
					async () => {
						if (generation !== sessionGeneration || activeLogoutGeneration !== null) {
							return STALE;
						}
						const context: SessionRefreshContext = {
							accessToken: state.accessToken,
							refreshToken: transport === "body" ? state.refreshToken : null,
							transport,
						};
						const invoke = () => refreshOperation(context);
						try {
							const result = await invoke();
							return result;
						} catch (error) {
							if (
								(isAuthTokenInvalidError(error) || isCsrfInvalidError(error)) &&
								generation === sessionGeneration &&
								activeLogoutGeneration === null
							) {
								return await invoke();
							}
							throw error;
						}
					},
					() => generation !== sessionGeneration,
				);

				if (
					locked.kind === "stale" ||
					generation !== sessionGeneration ||
					(locked.kind === "value" && (locked.value as unknown) === STALE)
				) {
					return { status: "stale", state: getState() };
				}

				const result = locked.value as TResult;
				const tokens = tokensFromResult(result);
				const previousSessionId = state.sessionId ?? revokedSessionId;
				const returnedSessionId = normalizeSessionId(tokens.sessionId);
				const isReplaced =
					previousSessionId !== null &&
					returnedSessionId !== null &&
					returnedSessionId !== previousSessionId;

				revokedSessionId = null;
				if (isReplaced) {
					const next = tokensToState(tokens, false);
					bumpGeneration();
					state = {
						...state,
						...next,
						refreshing: false,
						refreshFailure: null,
						rateLimited: false,
					};
					replacedEvent = {
						previousSessionId,
						sessionId: returnedSessionId,
						result,
						tokens,
					};
					outcome = {
						status: "replaced",
						previousSessionId,
						sessionId: returnedSessionId,
						result,
						tokens,
						accessToken: next.accessToken,
						state: getState(),
					};
				} else {
					const next = tokensToState(tokens, true);
					state = {
						...state,
						...next,
						refreshing: false,
						refreshFailure: null,
						rateLimited: false,
					};
					outcome = {
						status: "success",
						result,
						tokens,
						accessToken: next.accessToken,
						state: getState(),
					};
				}
			} catch (error) {
				if (generation !== sessionGeneration) {
					return { status: "stale", state: getState() };
				}

				if (isTransientRefreshError(error)) {
					const rateLimited = isRefreshRateLimitedError(error);
					state = {
						...state,
						refreshing: false,
						refreshFailure: "transient",
						rateLimited,
					};
					notify();
					return {
						status: "temporary",
						error,
						rateLimited,
						state: getState(),
					};
				}

				revokedSessionId = state.sessionId ?? revokedSessionId;
				bumpGeneration();
				state = {
					accessToken: null,
					refreshToken: null,
					sessionId: null,
					expiresAt: null,
					refreshing: false,
					refreshFailure: "revoked",
					rateLimited: false,
				};
				notify();
				if (triggerLogoutCallback && hadKnownSession) {
					options.onLogout?.({ reason: "revoked", error });
				}
				return { status: "revoked", error, state: getState() };
			} finally {
				if (controller) lockWaitControllers.delete(controller);
				if (refreshPromise === pending) refreshPromise = null;
			}

			notify();
			if (replacedEvent !== null) {
				try {
					options.onSessionReplaced?.(replacedEvent);
				} catch {
					// Preserve the replaced outcome and new session state if the app callback throws.
				}
			}
			return outcome;
		});

		refreshPromise = pending;
		return pending;
	}

	function refresh(
		operation?: SessionRefreshOperation<TResult>,
		refreshOptions?: { suppressLogoutCallback?: boolean },
	): Promise<SessionRefreshOutcome<TResult>> {
		return startRefresh(operation, !(refreshOptions?.suppressLogoutCallback ?? false));
	}

	async function renew(operation: (accessToken: string) => Promise<TResult | null>): Promise<void> {
		const generation = sessionGeneration;
		const isGone = () => generation !== sessionGeneration;
		const attempt = async (): Promise<void> => {
			// A refresh that is due takes the lock itself, so it cannot wait until we hold it.
			const known = await getTokenProvider()();
			const controller = new AbortController();
			lockWaitControllers.add(controller);
			try {
				const locked = await runWithLock(
					lockName,
					controller,
					lockWaitTimeoutMs,
					// Another tab's turn may have come first, but this page's token is still good.
					async () => (known === null ? STALE : await operation(state.accessToken ?? known)),
					isGone,
				);
				if (locked.kind === "stale" || locked.value === STALE) {
					throw new UnderlayHttpError(0, "Session changed", {
						error: { code: "session_changed", message: "Session changed" },
					});
				}
				if (locked.value !== null) {
					updateState(tokensToState(tokensFromResult(locked.value as TResult), true));
				}
			} finally {
				lockWaitControllers.delete(controller);
			}
		};
		try {
			await attempt();
		} catch (error) {
			const refused = (error as { status?: unknown } | null)?.status === 401;
			if (!refused) throw error;
			const outcome = isGone() ? null : await startRefresh(undefined, true);
			if (
				isGone() ||
				outcome?.status === "revoked" ||
				outcome?.status === "replaced" ||
				outcome?.status === "stale"
			) {
				throw new UnderlayHttpError(0, "Session changed", {
					error: { code: "session_changed", message: "Session changed" },
				});
			}
			if (outcome?.status !== "success") throw error;
			await attempt();
		}
	}

	function initialize(
		operation?: SessionRefreshOperation<TResult>,
	): Promise<SessionRefreshOutcome<TResult>> {
		return startRefresh(operation, false);
	}

	function getTokenProvider(): () => Promise<string | null> {
		return async () => {
			if (activeLogoutGeneration !== null || !hasKnownSession()) return null;
			const providerGeneration = sessionGeneration;

			if (isExpired(refreshBufferSeconds)) {
				const outcome = await startRefresh(undefined, true);
				if (providerGeneration !== sessionGeneration) return null;
				if (outcome.status === "replaced") return null;
				if (outcome.status === "revoked") return null;
				if (outcome.status === "temporary" && isExpired(0)) return null;
			}

			if (providerGeneration !== sessionGeneration) return null;
			return state.accessToken;
		};
	}

	return {
		transport,
		lockName,
		canRefresh: Boolean(options.refresh),
		getState,
		subscribe(listener) {
			listeners.add(listener);
			listener(getState());
			return () => {
				listeners.delete(listener);
			};
		},
		getAccessToken: () => state.accessToken,
		getRefreshToken: () => (transport === "body" ? state.refreshToken : null),
		getSessionId: () => state.sessionId,
		getExpiresAt: () => state.expiresAt,
		getSessionGeneration: () => sessionGeneration,
		isExpired,
		isAuthenticated: () => state.accessToken !== null && !isExpired(0),
		login,
		setSession,
		logout,
		refresh,
		renew,
		initialize,
		getTokenProvider,
	};
}

let appSessionCoordinator: SessionCoordinator<any> | null = null;
let appSessionOrigins = new Set<string>();

/**
 * Bind one browser-wide session coordinator for the named API origins so
 * per-call HTTP clients on those origins share its token state, refresh
 * promise, and Web Locks turn-taking. Clients for any other origin behave as
 * if nothing were bound. Pass `null` to clear the binding.
 *
 * This is browser-only process-global state. It throws during SSR because a
 * module-global coordinator would share tokens between concurrent server
 * requests. Server renders create a coordinator per request and pass it to
 * `createHttpClient({ session })` (or use a per-request `auth.tokenStore`).
 */
export function configureSessionCoordinator<TResult>(
	coordinator: SessionCoordinator<TResult>,
	options: SessionCoordinatorBindingOptions,
): void;
export function configureSessionCoordinator(coordinator: null): void;
export function configureSessionCoordinator<TResult>(
	coordinator: SessionCoordinator<TResult> | null,
	options?: SessionCoordinatorBindingOptions,
): void {
	if (typeof window === "undefined") {
		throw new Error(
			"configureSessionCoordinator() was called during SSR. It binds process-global " +
				"session state that would be shared across concurrent server requests and can leak " +
				"tokens between users. Call it only in the browser (onMount or a `typeof window !== " +
				"'undefined'` guard), and pass a per-request session coordinator to createHttpClient() " +
				"on the server.",
		);
	}
	if (coordinator === null) {
		appSessionCoordinator = null;
		appSessionOrigins = new Set();
		return;
	}
	const origins = parseBindingOrigins(options);
	appSessionCoordinator = coordinator as SessionCoordinator<any>;
	appSessionOrigins = origins;
}

/**
 * The browser-bound session coordinator, if any. When `baseUrl` is supplied,
 * returns the coordinator only if `baseUrl` matches one of the bound origins.
 * Always null during SSR so clients created there cannot accidentally reuse
 * browser tokens.
 */
export function getSessionCoordinator(baseUrl?: string): SessionCoordinator<any> | null {
	if (typeof window === "undefined" || appSessionCoordinator === null) return null;
	if (baseUrl === undefined) return appSessionCoordinator;
	const origin = parseHttpOrigin(baseUrl);
	if (origin === null || !appSessionOrigins.has(origin)) return null;
	return appSessionCoordinator;
}
