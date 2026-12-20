import {
	isAuthTokenInvalidError,
	isRefreshRateLimitedError,
	isTransientRefreshError,
} from "./refresh-errors";

export {
	isAuthTokenInvalidError,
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
	/** Seconds before expiry to refresh proactively. Defaults to 60. */
	refreshBufferSeconds?: number;
	/** Fallback access-token lifetime when the result carries no expiry. Defaults to 900. */
	defaultExpiresInSeconds?: number;
	/** Called when a known session ends through explicit logout or a revoked refresh. */
	onLogout?: (event: SessionLogoutEvent) => void;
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

	/** Restore on startup via refresh without calling `onLogout` on refusal. */
	initialize(operation?: SessionRefreshOperation<TResult>): Promise<SessionRefreshOutcome<TResult>>;

	/** Expiry-aware provider for HTTP clients. Returns null during logout or with no known session. */
	getTokenProvider(): () => Promise<string | null>;
}

const STALE = Symbol("underlay.session.stale");
const DEFAULT_LOCK_NAME = "underlay-auth-refresh";

type LockedResult<T> = { kind: "stale" } | { kind: "value"; value: T };

function cloneState(state: SessionState): SessionState {
	return { ...state };
}

function runWithLock<T>(
	lockName: string,
	controller: AbortController | undefined,
	operation: () => Promise<T>,
	isGone: () => boolean,
): Promise<LockedResult<T>> {
	if (isGone()) return Promise.resolve({ kind: "stale" });

	const locks =
		typeof navigator === "undefined"
			? undefined
			: (navigator as Navigator & { locks?: LockManager }).locks;

	if (!locks || typeof locks.request !== "function") {
		return Promise.resolve(operation()).then((value) => {
			if (isGone()) return { kind: "stale" as const };
			return { kind: "value" as const, value };
		});
	}

	let enteredOperation = false;

	const invoke = async (): Promise<T | typeof STALE> => {
		if (isGone()) return STALE;
		enteredOperation = true;
		return await operation();
	};

	let lockPromise: Promise<T | typeof STALE>;
	try {
		lockPromise = controller
			? (locks.request(lockName, { signal: controller.signal }, invoke) as Promise<
					T | typeof STALE
				>)
			: (locks.request(lockName, invoke) as Promise<T | typeof STALE>);
	} catch {
		if (isGone()) return Promise.resolve({ kind: "stale" });
		return Promise.resolve(operation()).then((value) => {
			if (isGone()) return { kind: "stale" as const };
			return { kind: "value" as const, value };
		});
	}

	const lockWithFallback = lockPromise.then<T | typeof STALE, T | typeof STALE>(
		(value) => value,
		(error) => {
			if (enteredOperation) throw error;
			if (isGone()) return STALE;
			return operation();
		},
	);

	const staleOnGeneration = new Promise<typeof STALE>((resolve) => {
		if (!controller) return;
		if (controller.signal.aborted) {
			resolve(STALE);
			return;
		}
		controller.signal.addEventListener("abort", () => resolve(STALE), { once: true });
	});

	return Promise.race([lockWithFallback, staleOnGeneration]).then((settled) => {
		if (settled === STALE || isGone()) return { kind: "stale" as const };
		return { kind: "value" as const, value: settled as T };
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
	const refreshBufferSeconds = options.refreshBufferSeconds ?? 60;
	const defaultExpiresInSeconds = options.defaultExpiresInSeconds ?? 900;
	const now = options.now ?? (() => Date.now());
	const extractTokens =
		options.extractTokens ?? ((result: TResult) => result as unknown as SessionTokens);

	let state: SessionState = {
		accessToken: null,
		refreshToken: null,
		expiresAt: null,
		refreshing: false,
		refreshFailure: null,
		rateLimited: false,
	};
	const listeners = new Set<(next: SessionState) => void>();

	let sessionGeneration = 0;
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
		return { accessToken: tokens.accessToken, refreshToken, expiresAt };
	}

	function setSession(result: TResult): void {
		const tokens = tokensFromResult(result);
		const next = tokensToState(tokens, false);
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
			try {
				const refreshOperation = operation ?? options.refresh;
				if (!refreshOperation) {
					throw new Error("No refresh handler configured");
				}

				const locked = await runWithLock(
					lockName,
					controller,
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
								isAuthTokenInvalidError(error) &&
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
				const next = tokensToState(tokens, true);
				state = {
					...state,
					...next,
					refreshing: false,
					refreshFailure: null,
					rateLimited: false,
				};
				notify();
				return {
					status: "success",
					result,
					tokens,
					accessToken: next.accessToken,
					state: getState(),
				};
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

				state = {
					accessToken: null,
					refreshToken: null,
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
		getExpiresAt: () => state.expiresAt,
		getSessionGeneration: () => sessionGeneration,
		isExpired,
		isAuthenticated: () => state.accessToken !== null && !isExpired(0),
		login,
		setSession,
		logout,
		refresh,
		initialize,
		getTokenProvider,
	};
}

let appSessionCoordinator: SessionCoordinator<any> | null = null;

/**
 * Bind one browser-wide session coordinator so every per-call HTTP client
 * shares its token state, refresh promise, and Web Locks turn-taking.
 *
 * This is browser-only process-global state. It throws during SSR because a
 * module-global coordinator would share tokens between concurrent server
 * requests. Server renders create a coordinator per request and pass it to
 * `createHttpClient({ session })` (or use a per-request `auth.tokenStore`).
 */
export function configureSessionCoordinator<TResult>(
	coordinator: SessionCoordinator<TResult> | null,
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
	appSessionCoordinator = coordinator as SessionCoordinator<any> | null;
}

/**
 * The browser-bound session coordinator, if any. Always null during SSR so
 * clients created there cannot accidentally reuse browser tokens.
 */
export function getSessionCoordinator(): SessionCoordinator<any> | null {
	if (typeof window === "undefined") return null;
	return appSessionCoordinator;
}
