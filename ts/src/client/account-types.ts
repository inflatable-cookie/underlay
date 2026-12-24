/**
 * What the shared account handlers take and give, field for field as `accounts::http::types`
 * in `underlay-auth` has them. What only body mode uses is left out: a page never sees a
 * refresh token.
 */

export type Method =
	"password" | "email_totp" | "totp" | "recovery_code" | "passkey" | "oauth_google";

/** An action to prove. An app's own is `product.` and a name. */
export type Purpose =
	| "password_set"
	| "password_change"
	| "email_change"
	| "passkey_add"
	| "authenticator_add"
	| "google_add"
	| "passkey_remove"
	| "authenticator_remove"
	| "google_remove"
	| `product.${string}`;

export interface AddressRequest {
	email: string;
	/** The attempt this one replaces. */
	resend?: string;
}

export interface EmailEntryFinish<Answers> {
	attempt_id: string;
	code: string;
	/** From the authenticator, or a recovery code. Send it after `auth.2fa_required`. */
	second_factor_code?: string;
	/** The app's sign-up answers, for an address that has no account. */
	answers?: Answers;
}

export interface PasswordSignIn {
	email: string;
	password: string;
	/** Ask for a second factor even where the rules do not. */
	second_factor?: boolean;
}

export interface SecondFactorCode {
	login_state_id: string;
	code: string;
}

export interface SecondFactorByEmail {
	login_state_id: string;
}

export interface FactorSetupStart {
	setup_state_id: string;
}

export interface AuthenticatorFinish {
	setup_state_id: string;
	code: string;
}

export interface PasskeyCreated {
	challenge_id: string;
	credential: unknown;
	name?: string;
}

export interface PasskeyStart {
	/** Leave it out to let the browser offer every passkey it has. */
	email?: string;
}

export interface PasskeyAnswer {
	challenge_id: string;
	credential: unknown;
}

export interface PasskeyName {
	/** Leave it out to take the name away. */
	name?: string;
}

export interface ResetVerify {
	attempt_id: string;
	code: string;
}

export interface ResetFinish {
	proof_id: string;
	password: string;
}

export interface TypedCode {
	code: string;
}

export interface ActionRequest {
	purpose: Purpose;
	/** `passkey_remove` names the passkey's ID here. */
	target?: string;
}

export interface ActionCode extends ActionRequest {
	purpose: Purpose;
	target?: string;
	code: string;
}

export interface ActionPassword extends ActionRequest {
	purpose: Purpose;
	target?: string;
	password: string;
}

export interface ActionPasskey extends ActionRequest {
	purpose: Purpose;
	target?: string;
	challenge_id: string;
	credential: unknown;
}

/** A proof is needed when the sign-in is over 15 minutes old. */
export interface MayProve {
	proof_id?: string;
}

export interface Proved {
	proof_id: string;
}

export interface PasswordSet {
	password: string;
	proof_id?: string;
}

/** Send the current password or a proof for `password_change`. */
export interface PasswordChange {
	password: string;
	current_password?: string;
	proof_id?: string;
}

export interface EmailChangeStart {
	email: string;
	proof_id: string;
}

export interface EmailChangeFinish {
	challenge_id: string;
	code: string;
}

export interface GoogleAddFinish {
	state: string;
	code?: string;
	error?: string;
}

export interface GoogleFinish<Answers> {
	state: string;
	code?: string;
	error?: string;
	answers?: Answers;
}

export interface GoogleConfirm<Answers> {
	attempt_id: string;
	code: string;
	answers?: Answers;
}

export interface GoogleAddBegin {
	proof_id?: string;
}

export interface SignOutEverywhere {
	/** Leave this session going. */
	keep_this?: boolean;
}

export interface AccountUser {
	id: string;
	email: string;
	email_verified: boolean;
}

export interface SecondFactorStatus {
	enrolled: boolean;
	/** When this session last proved it. */
	proved_at: string | null;
	/** Areas that need it are open until then. */
	until: string | null;
}

/** What proving the address for the first time did to the account's methods. */
export interface FirstProofReply {
	removed: Method[];
	kept: Method[];
}

/** As it comes from the server. The app's own fields sit beside these. */
export interface SignedInReply {
	access_token: string;
	access_token_expires_at: string;
	/** When the session ends if nobody refreshes it. */
	refresh_token_expires_at: string;
	session_id: string;
	user: AccountUser;
	roles: string[];
	/** Not there after a refresh or a raise. */
	auth_outcome?: "signup" | "signin";
	second_factor: SecondFactorStatus;
	/** There if this was the first proof of the address. Tell the person. */
	first_proof?: FirstProofReply;
}

/** Who is signed in. The access token stays in the session coordinator. */
export type SignedIn<Fields = object> = Omit<SignedInReply, "access_token"> & Fields;

export interface AttemptStarted {
	attempt_id: string;
}

export interface SecondFactorNeeded {
	login_state_id: string;
	/** `email_totp` alone means that a code has been sent. Beside `totp`, ask for it. */
	choices: Method[];
}

export interface FactorSetupNeeded {
	setup_state_id: string;
}

/** How a sign-in went on. */
export type SignInReply<Fields = object> =
	| ({ status: "signed_in" } & SignedIn<Fields>)
	| ({ status: "second_factor" } & SecondFactorNeeded)
	| ({ status: "factor_setup" } & FactorSetupNeeded)
	| ({ status: "email_code" } & AttemptStarted);

export interface CodeSentReply {
	expires_at: string;
}

export interface ProofReply {
	proof_id: string;
	expires_at: string;
}

export interface ResetDone {
	first_proof?: FirstProofReply;
}

/** Show it once. */
export interface AuthenticatorSetupReply {
	setup_state_id: string;
	secret: string;
	otpauth_uri: string;
	qr_svg: string;
	expires_at: string;
}

export interface AuthenticatorOnReply<Fields = object> {
	/** Show them once. */
	recovery_codes: string[];
	session: SignedIn<Fields> | null;
}

export interface PasskeyChallengeReply {
	challenge_id: string;
	options: unknown;
	expires_at: string;
}

export interface PasskeyCreationReply {
	challenge_id: string;
	options: unknown;
	expires_at: string;
}

export interface PasskeyAddedReply<Fields = object> {
	passkey_id: string;
	/** Null if a passkey is no second factor here, and nothing else changed. */
	session: SignedIn<Fields> | null;
}

export interface GoogleStarted {
	authorization_url: string;
}

export interface EmailChangeStarted {
	challenge_id: string;
	expires_at: string;
}

export interface MethodReply {
	method: Method;
	/** Renames or removes it. */
	passkey_id?: string;
	/** A passkey's name, or the address of a Google account. */
	label: string | null;
	added_at: string;
	last_used_at: string | null;
}

export interface MethodsReply {
	email: string;
	email_verified: boolean;
	methods: MethodReply[];
}

export interface SessionReply {
	session_id: string;
	/** The one that asks. */
	current: boolean;
	device: "personal" | "shared";
	methods: Method[];
	ip_address: string | null;
	user_agent: string | null;
	created_at: string;
	last_used_at: string;
	ends_at: string;
}
