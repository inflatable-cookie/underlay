import type {
	ActionCode,
	ActionPasskey,
	ActionPassword,
	ActionRequest,
	AddressRequest,
	AttemptStarted,
	AuthenticatorFinish,
	AuthenticatorOnReply,
	AuthenticatorSetupReply,
	CodeSentReply,
	EmailChangeFinish,
	EmailChangeStart,
	EmailChangeStarted,
	EmailEntryFinish,
	FactorSetupStart,
	GoogleAddBegin,
	GoogleAddFinish,
	GoogleConfirm,
	GoogleFinish,
	GoogleStarted,
	MayProve,
	MethodsReply,
	PasskeyAddedReply,
	PasskeyAnswer,
	PasskeyChallengeReply,
	PasskeyCreated,
	PasskeyCreationReply,
	PasskeyName,
	PasskeyStart,
	PasswordChange,
	PasswordSet,
	PasswordSignIn,
	ProofReply,
	Proved,
	ResetDone,
	ResetFinish,
	ResetVerify,
	SecondFactorByEmail,
	SecondFactorCode,
	SecondFactorNeeded,
	SessionReply,
	SignedIn,
	SignedInReply,
	SignInReply,
	SignOutEverywhere,
	TypedCode,
} from "./account-types";
import { UnderlayHttpError } from "./errors";
import { createHttpClient } from "./http";
import type { HttpClient, HttpMethod } from "./http-types";
import {
	createSessionCoordinator,
	type SessionCoordinator,
	type SessionCoordinatorOptions,
} from "./session";

export type * from "./account-types";

export interface CallOptions {
	/** Abort it when the person leaves. A sign-in that was aborted signs nobody in here. */
	signal?: AbortSignal;
}

type Call<Ask, Reply> = (ask: Ask, options?: CallOptions) => Promise<Reply>;
type Bare<Reply> = (ask?: undefined, options?: CallOptions) => Promise<Reply>;
/** The ID in the path. */
type Named = { id: string };

/** One for each shared handler, named as it is there. */
export interface AccountCalls<Fields = object, Answers = unknown> {
	emailEntryStart: Call<AddressRequest, AttemptStarted>;
	emailEntryFinish: Call<EmailEntryFinish<Answers>, SignedIn<Fields>>;
	passwordSignIn: Call<PasswordSignIn, SignInReply<Fields>>;
	secondFactor: Call<SecondFactorCode, SignInReply<Fields>>;
	secondFactorByEmail: Call<SecondFactorByEmail, SecondFactorNeeded>;
	firstAuthenticatorStart: Call<FactorSetupStart, AuthenticatorSetupReply>;
	firstAuthenticatorFinish: Call<AuthenticatorFinish, AuthenticatorOnReply<Fields>>;
	firstPasskeyStart: Call<FactorSetupStart, PasskeyCreationReply>;
	firstPasskeyFinish: Call<PasskeyCreated, PasskeyAddedReply<Fields>>;
	passkeyStart: Call<PasskeyStart, PasskeyChallengeReply>;
	passkeyFinish: Call<PasskeyAnswer, SignedIn<Fields>>;
	resetStart: Call<AddressRequest, AttemptStarted>;
	resetVerify: Call<ResetVerify, ProofReply>;
	resetFinish: Call<ResetFinish, ResetDone>;
	googleStart: Bare<GoogleStarted>;
	googleFinish: Call<GoogleFinish<Answers>, SignInReply<Fields>>;
	googleConfirm: Call<GoogleConfirm<Answers>, SignedIn<Fields>>;

	/** `keep_this` leaves this session going. Without it nobody is signed in here afterwards. */
	signOutEverywhere: Call<SignOutEverywhere, void>;
	sessions: Bare<SessionReply[]>;
	endSession: Call<Named, void>;
	/** Its `etag` goes with `emailChangeStart`. */
	methods: Bare<MethodsReply & { etag: string }>;
	verifyEmailStart: Bare<CodeSentReply>;
	verifyEmailFinish: Call<TypedCode, void>;
	requestCode: Call<ActionRequest, CodeSentReply>;
	proveByCode: Call<ActionCode, ProofReply>;
	proveByAuthenticator: Call<ActionCode, ProofReply>;
	proveByPassword: Call<ActionPassword, ProofReply>;
	proveByPasskeyStart: Call<ActionRequest, PasskeyChallengeReply>;
	proveByPasskeyFinish: Call<ActionPasskey, ProofReply>;
	raiseByAuthenticator: Call<TypedCode, SignedIn<Fields>>;
	raiseByEmailStart: Bare<CodeSentReply>;
	raiseByEmailFinish: Call<TypedCode, SignedIn<Fields>>;
	raiseByPasskeyStart: Bare<PasskeyChallengeReply>;
	raiseByPasskeyFinish: Call<PasskeyAnswer, SignedIn<Fields>>;
	authenticatorStart: Call<MayProve, AuthenticatorSetupReply>;
	authenticatorFinish: Call<AuthenticatorFinish, AuthenticatorOnReply<Fields>>;
	authenticatorRemove: Call<Proved, void>;
	passkeyAddStart: Call<MayProve, PasskeyCreationReply>;
	passkeyAddFinish: Call<PasskeyCreated, PasskeyAddedReply<Fields>>;
	passkeyRename: Call<PasskeyName & Named, void>;
	passkeyRemove: Call<Proved & Named, void>;
	passwordSet: Call<PasswordSet, void>;
	/** It ends every session, so nobody is signed in here afterwards. */
	passwordChange: Call<PasswordChange, void>;
	emailChangeStart: Call<EmailChangeStart & { etag: string }, EmailChangeStarted>;
	emailChangeFinish: Call<EmailChangeFinish, void>;
	googleAddStart: Call<GoogleAddBegin, GoogleStarted>;
	googleAddFinish: Call<GoogleAddFinish, void>;
	googleRemove: Call<Proved, void>;
}

type CallName = keyof AccountCalls;
export type AccountHandler = CallName | "csrfToken" | "refresh" | "signOut";

/** How each call stands to the session. */
const CALLS: Record<CallName, "public" | "in session" | "renews session" | "ends session"> = {
	emailEntryStart: "public",
	emailEntryFinish: "public",
	passwordSignIn: "public",
	secondFactor: "public",
	secondFactorByEmail: "public",
	firstAuthenticatorStart: "public",
	firstAuthenticatorFinish: "public",
	firstPasskeyStart: "public",
	firstPasskeyFinish: "public",
	passkeyStart: "public",
	passkeyFinish: "public",
	resetStart: "public",
	resetVerify: "public",
	resetFinish: "public",
	googleStart: "public",
	googleFinish: "public",
	googleConfirm: "public",
	signOutEverywhere: "ends session",
	sessions: "in session",
	endSession: "ends session",
	methods: "in session",
	verifyEmailStart: "in session",
	verifyEmailFinish: "in session",
	requestCode: "in session",
	proveByCode: "in session",
	proveByAuthenticator: "in session",
	proveByPassword: "in session",
	proveByPasskeyStart: "in session",
	proveByPasskeyFinish: "in session",
	raiseByAuthenticator: "renews session",
	raiseByEmailStart: "in session",
	raiseByEmailFinish: "renews session",
	raiseByPasskeyStart: "in session",
	raiseByPasskeyFinish: "renews session",
	authenticatorStart: "in session",
	authenticatorFinish: "renews session",
	authenticatorRemove: "in session",
	passkeyAddStart: "in session",
	passkeyAddFinish: "renews session",
	passkeyRename: "in session",
	passkeyRemove: "in session",
	passwordSet: "in session",
	passwordChange: "ends session",
	emailChangeStart: "in session",
	emailChangeFinish: "in session",
	googleAddStart: "in session",
	googleAddFinish: "in session",
	googleRemove: "in session",
};

export interface AccountsClientOptions<Fields = object> extends Pick<
	SessionCoordinatorOptions,
	"lockName" | "onLogout"
> {
	baseUrl: string;
	/**
	 * Where the app mounted each handler it uses, such as `"/v1/auth/login"`. Put the
	 * method first if it is not POST, or not GET for `csrfToken`, `methods` and `sessions`:
	 * `"DELETE /v1/auth/passkeys/{id}"`. `csrfToken`, `refresh` and `signOut` are needed.
	 */
	paths: Partial<Record<AccountHandler, string>> &
		Record<"csrfToken" | "refresh" | "signOut", string>;
	/**
	 * The codes a route of this app sends in place of the shared ones, by handler, such as
	 * `{ passwordSignIn: { "auth.login_failed": "auth.wrong_credentials" } }`. Everything
	 * here gives the shared code.
	 */
	renames?: Partial<Record<AccountHandler, Record<string, string>>>;
	/** Called with who is signed in when that is new or renewed, and with null when it ends. */
	onChange?: (who: SignedIn<Fields> | null) => void;
	fetch?: typeof globalThis.fetch;
	/** Defaults to 20 seconds, because a sign-in may wait for Google. */
	timeoutMs?: number;
}

export interface AccountsClient<Fields = object, Answers = unknown> extends AccountCalls<
	Fields,
	Answers
> {
	/** Owns the tokens. Give it to `configureSessionCoordinator` for the app's other calls. */
	readonly session: SessionCoordinator<SignedInReply>;
	/**
	 * End this session. Nobody is signed in here afterwards. If it rejects, the server could
	 * not end it and a reload may sign the person in again: tell them, and offer it again.
	 */
	signOut(): Promise<void>;
}

const GETS: ReadonlySet<string> = new Set(["csrfToken", "methods", "sessions"]);

/** The session in a reply, if it has one. */
function sessionIn(reply: unknown): SignedInReply | null {
	const found = reply as { access_token?: string; session?: SignedInReply | null } | undefined;
	if (found?.access_token) return found as SignedInReply;
	return found?.session ?? null;
}

function withoutToken<T extends object>(reply: T): Omit<T, "access_token"> {
	const { access_token: _, ...rest } = reply as T & { access_token?: string };
	return rest as Omit<T, "access_token">;
}

/**
 * Typed calls for the shared account handlers, and the session they start, renew and end.
 * Create one in the browser only: on a server it would be shared between people.
 */
export function createAccountsClient<Fields = object, Answers = unknown>(
	options: AccountsClientOptions<Fields>,
): AccountsClient<Fields, Answers> {
	const http = {
		baseUrl: options.baseUrl,
		fetch: options.fetch,
		timeoutMs: options.timeoutMs ?? 20_000,
		maxRetries: 0,
		credentials: "include" as const,
	};
	const asNobody = createHttpClient({ ...http, session: false });

	async function send(
		client: HttpClient,
		name: AccountHandler,
		ask: object = {},
		headers: Record<string, string> = {},
		signal?: AbortSignal,
	): Promise<unknown> {
		const mounted = options.paths[name];
		if (!mounted) throw new Error(`No path was given for ${name}`);
		const [path, method = GETS.has(name) ? "GET" : "POST"] = mounted.split(" ").reverse();
		const { id, etag, ...body } = ask as { id?: string; etag?: string };
		if (etag !== undefined) headers = { ...headers, "If-Match": etag };
		try {
			const reply = await client.requestWithMeta<{ data: object }>(
				{
					method: method as HttpMethod,
					path: path.replace("{id}", encodeURIComponent(id ?? "")),
					headers,
					body: method === "GET" ? undefined : body,
				},
				{ signal },
			);
			const data = reply.body?.data;
			// A page should not be sent a refresh token. If it is, it goes no further.
			for (const part of [data, sessionIn(data)]) {
				if (part) delete (part as { refresh_token?: string }).refresh_token;
			}
			return name === "methods" ? { ...data, etag: reply.headers.etag } : data;
		} catch (error) {
			const shared = error instanceof UnderlayHttpError && options.renames?.[name];
			const code = shared && error.code !== undefined && shared[error.code];
			if (!code) throw error;
			const { status, message, retryAfter } = error;
			throw new UnderlayHttpError(status, message, { error: { code, message } }, retryAfter);
		}
	}

	/** Not kept: another tab's sign-out changes it. */
	async function withCsrf(name: "refresh" | "signOut"): Promise<unknown> {
		const { csrf_token } = (await send(asNobody, "csrfToken")) as { csrf_token: string };
		return send(asNobody, name, {}, { "x-csrf-token": csrf_token });
	}

	/** Whose access token the coordinator took last, and what the app was told. */
	type Taken = { token: string; who: SignedIn<Fields> } | null;
	let taken: Taken = null;
	let told: Taken = null;
	const session = createSessionCoordinator<SignedInReply>({
		lockName: options.lockName,
		onLogout: options.onLogout,
		refresh: async () => (await withCsrf("refresh")) as SignedInReply,
		extractTokens(reply) {
			taken = { token: reply.access_token, who: withoutToken(reply) as SignedIn<Fields> };
			return {
				accessToken: reply.access_token,
				sessionId: reply.session_id,
				expiresAt: Date.parse(reply.access_token_expires_at),
			};
		},
	});
	session.subscribe(({ accessToken }) => {
		if (accessToken === null) taken = null;
		else if (taken?.token !== accessToken) return;
		if (taken === told) return;
		told = taken;
		options.onChange?.(taken && taken.who);
	});
	const inSession = createHttpClient({ ...http, session });

	async function call(name: CallName, ask?: object, { signal }: CallOptions = {}) {
		const kind = CALLS[name];
		let reply: unknown;
		if (kind === "public") {
			reply = await send(asNobody, name, ask, {}, signal);
			if (signal?.aborted) {
				const message = "Request aborted";
				throw new UnderlayHttpError(0, message, { error: { code: "aborted", message } });
			}
			const started = sessionIn(reply);
			if (started) session.setSession(started);
		} else if (kind === "renews session") {
			// Not aborted, whatever the signal says: the server may have replaced the refresh
			// cookie already, and the browser has to hear of it.
			await session.renew(async (token) => {
				reply = await send(asNobody, name, ask, { Authorization: `Bearer ${token}` });
				return sessionIn(reply);
			});
		} else {
			const generation = session.getSessionGeneration();
			reply = await send(inSession, name, ask, {}, signal);
			const asked = ask as { id?: string; keep_this?: boolean } | undefined;
			const here = asked?.id ? asked.id === session.getSessionId() : !asked?.keep_this;
			if (kind === "ends session" && here && generation === session.getSessionGeneration()) {
				await session.logout();
			}
		}
		if (typeof reply !== "object" || reply === null || Array.isArray(reply)) return reply;
		const clean: { session?: SignedInReply | null } = withoutToken(reply);
		return clean.session ? { ...clean, session: withoutToken(clean.session) } : clean;
	}

	const calls = Object.fromEntries(
		(Object.keys(CALLS) as CallName[]).map((name) => [
			name,
			(ask?: object, callOptions?: CallOptions) => call(name, ask, callOptions),
		]),
	) as unknown as AccountCalls<Fields, Answers>;

	return {
		...calls,
		session,
		async signOut() {
			let failed: unknown;
			await session.logout(() =>
				withCsrf("signOut").catch((error: unknown) => {
					// A token that is refused has no session left, and its cookies are cleared.
					if ((error as { status?: unknown }).status !== 401) failed = error;
				}),
			);
			if (failed) throw failed;
		},
	};
}
