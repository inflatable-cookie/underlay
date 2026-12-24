//! What the handlers take and give. Requests hold what people type, so they cannot be
//! printed.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use underlay_core::RawUuid as Uuid;
use webauthn_rs::prelude::{
    CreationChallengeResponse, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};

use super::super::{
    ActionProof, AddressChangeStarted, AuthOutcome, AuthenticatorSetup, CodeSent, DeviceKind,
    FirstProof, Method, PasskeyChallenge, PasskeyCreation, PendingCode, PendingLogin,
    SecondFactorState, SessionSummary, SignInMethod, SignInMethods,
};

/// Ask for a code at an address.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AddressRequest {
    pub email: String,
    /// The attempt this one replaces.
    pub resend: Option<Uuid>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmailEntryFinish<A> {
    pub attempt_id: Uuid,
    pub code: String,
    /// From the authenticator, or a recovery code. Send it after `auth.2fa_required`.
    pub second_factor_code: Option<String>,
    /// The app's sign-up answers, for an address that has no account.
    pub answers: Option<A>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasswordSignIn {
    pub email: String,
    pub password: String,
    /// Ask for a second factor even where the rules do not.
    #[serde(default)]
    pub second_factor: bool,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SecondFactorCode {
    pub login_state_id: Uuid,
    pub code: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SecondFactorByEmail {
    pub login_state_id: Uuid,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FactorSetupStart {
    pub setup_state_id: Uuid,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuthenticatorFinish {
    pub setup_state_id: Uuid,
    pub code: String,
}

/// What `navigator.credentials.create()` gave.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasskeyCreated {
    pub challenge_id: Uuid,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub credential: RegisterPublicKeyCredential,
    pub name: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasskeyStart {
    /// Leave it out to let the browser offer every passkey it has.
    pub email: Option<String>,
}

/// What `navigator.credentials.get()` gave.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasskeyAnswer {
    pub challenge_id: Uuid,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub credential: PublicKeyCredential,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasskeyName {
    /// Empty takes the name away.
    pub name: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ResetVerify {
    pub attempt_id: Uuid,
    pub code: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ResetFinish {
    pub proof_id: Uuid,
    pub password: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TypedCode {
    pub code: String,
}

/// An action to prove, such as `password_change` or `product.export`.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ActionRequest {
    pub purpose: String,
    /// `passkey_remove` names the passkey's ID here.
    pub target: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ActionCode {
    pub purpose: String,
    pub target: Option<String>,
    pub code: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ActionPassword {
    pub purpose: String,
    pub target: Option<String>,
    pub password: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ActionPasskey {
    pub purpose: String,
    pub target: Option<String>,
    pub challenge_id: Uuid,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub credential: PublicKeyCredential,
}

/// A proof is needed when the sign-in is over 15 minutes old.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MayProve {
    pub proof_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Proved {
    pub proof_id: Uuid,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasswordSet {
    pub password: String,
    pub proof_id: Option<Uuid>,
}

/// Send the current password or a proof for `password_change`.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasswordChange {
    pub password: String,
    pub current_password: Option<String>,
    pub proof_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmailChangeStart {
    pub email: String,
    pub proof_id: Uuid,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmailChangeFinish {
    pub challenge_id: Uuid,
    pub code: String,
}

/// What Google sent the browser back with.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GoogleFinish<A> {
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
    /// In body mode, the value the start gave. A browser has it in a cookie.
    pub cookie: Option<String>,
    pub answers: Option<A>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GoogleAddFinish {
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
    /// As in the sign-in.
    pub cookie: Option<String>,
}

/// The code that `email_code` asked for.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GoogleConfirm<A> {
    pub attempt_id: Uuid,
    pub code: String,
    /// As in the finish.
    pub cookie: Option<String>,
    pub answers: Option<A>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GoogleBegin {
    /// In body mode, the value from an earlier start.
    pub cookie: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GoogleAddBegin {
    pub proof_id: Option<Uuid>,
    /// In body mode, the value from an earlier start.
    pub cookie: Option<String>,
}

/// Only body mode sends one. A browser has it in a cookie.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RefreshRequest {
    pub refresh_token: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SignOutEverywhere {
    /// Leave this session going.
    #[serde(default)]
    pub keep_this: bool,
}

/// A session, with the app's own fields beside these.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SignedInReply<F> {
    pub access_token: String,
    pub access_token_expires_at: DateTime<Utc>,
    /// Only in body mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// When the session ends if nobody refreshes it.
    pub refresh_token_expires_at: DateTime<Utc>,
    pub session_id: Uuid,
    pub user: AccountUser,
    pub roles: Vec<String>,
    /// Not there after a refresh or a raise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_outcome: Option<AuthOutcome>,
    pub second_factor: SecondFactorStatus,
    /// There if this was the first proof of the address. Tell the person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_proof: Option<FirstProofReply>,
    #[serde(flatten)]
    pub fields: F,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AccountUser {
    pub id: Uuid,
    pub email: String,
    pub email_verified: bool,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SecondFactorStatus {
    pub enrolled: bool,
    /// When this session last proved it.
    pub proved_at: Option<DateTime<Utc>>,
    /// Areas that need it are open until then.
    pub until: Option<DateTime<Utc>>,
}

/// What proving the address for the first time did to the account's methods.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FirstProofReply {
    pub removed: Vec<Method>,
    pub kept: Vec<Method>,
}

/// A code may be on its way. Send this back with it.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AttemptStarted {
    pub attempt_id: Uuid,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SecondFactorNeeded {
    pub login_state_id: Uuid,
    /// `email_totp` alone means that a code has been sent. Beside `totp`, ask for it.
    pub choices: Vec<Method>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FactorSetupNeeded {
    pub setup_state_id: Uuid,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CodeSentReply {
    pub expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProofReply {
    pub proof_id: Uuid,
    pub expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ResetDone {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_proof: Option<FirstProofReply>,
}

/// Show it once.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuthenticatorSetupReply {
    pub setup_state_id: Uuid,
    pub secret: String,
    pub otpauth_uri: String,
    pub qr_svg: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AuthenticatorOnReply<F> {
    /// Show them once.
    pub recovery_codes: Vec<String>,
    pub session: Option<SignedInReply<F>>,
}

/// Pass `options` to `navigator.credentials.get()`.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasskeyChallengeReply {
    pub challenge_id: Uuid,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub options: RequestChallengeResponse,
    pub expires_at: DateTime<Utc>,
}

/// Pass `options` to `navigator.credentials.create()`.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasskeyCreationReply {
    pub challenge_id: Uuid,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub options: CreationChallengeResponse,
    pub expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PasskeyAddedReply<F> {
    pub passkey_id: Uuid,
    /// Null if a passkey is no second factor here, and nothing else changed.
    pub session: Option<SignedInReply<F>>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct GoogleStarted {
    /// Send the browser here.
    pub authorization_url: String,
    /// Only in body mode. Keep it to yourself and send it back at the finish.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cookie: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmailChangeStarted {
    pub challenge_id: Uuid,
    pub expires_at: DateTime<Utc>,
}

/// The `ETag` of this reply goes in `If-Match` when the address is changed.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MethodsReply {
    pub email: String,
    pub email_verified: bool,
    pub methods: Vec<MethodReply>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MethodReply {
    pub method: Method,
    /// Renames or removes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passkey_id: Option<Uuid>,
    /// A passkey's name, or the address of a Google account.
    pub label: Option<String>,
    pub added_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SessionReply {
    pub session_id: Uuid,
    /// The one that asks.
    pub current: bool,
    pub device: DeviceKind,
    pub methods: Vec<Method>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CsrfToken {
    /// Send it as `x-csrf-token` with a refresh and a sign-out.
    pub csrf_token: String,
}

/// How a sign-in went on.
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "status", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // It is written at once.
pub enum SignInReply<F> {
    SignedIn(SignedInReply<F>),
    SecondFactor(SecondFactorNeeded),
    /// Nobody is signed in until a second factor is added.
    FactorSetup(FactorSetupNeeded),
    /// After Google: a code was sent, for the confirm handler.
    EmailCode(AttemptStarted),
}

/// For an app that adds none.
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct NoFields {}

macro_rules! from {
    ($($from:ident($value:ident) -> $to:ident { $($field:ident: $what:expr,)* })+) => {$(
        impl From<$from> for $to {
            fn from($value: $from) -> Self {
                Self { $($field: $what,)* }
            }
        }
    )+};
}

from! {
    SecondFactorState(state) -> SecondFactorStatus {
        enrolled: state.enrolled,
        proved_at: state.proved_at,
        until: state.raised_until,
    }
    FirstProof(first) -> FirstProofReply {
        removed: first.removed,
        kept: first.kept,
    }
    PendingCode(pending) -> AttemptStarted {
        attempt_id: pending.attempt_id.into_inner(),
    }
    PendingLogin(pending) -> SecondFactorNeeded {
        login_state_id: pending.login_state_id.into_inner(),
        choices: pending.choices,
    }
    CodeSent(sent) -> CodeSentReply {
        expires_at: sent.expires_at,
    }
    ActionProof(proof) -> ProofReply {
        proof_id: proof.id.into_inner(),
        expires_at: proof.expires_at,
    }
    AuthenticatorSetup(setup) -> AuthenticatorSetupReply {
        setup_state_id: setup.setup_state_id.into_inner(),
        secret: setup.secret.expose().to_string(),
        otpauth_uri: setup.otpauth_uri.expose().to_string(),
        qr_svg: setup.qr_svg.expose().to_string(),
        expires_at: setup.expires_at,
    }
    PasskeyChallenge(challenge) -> PasskeyChallengeReply {
        challenge_id: challenge.challenge_id.into_inner(),
        options: challenge.options,
        expires_at: challenge.expires_at,
    }
    PasskeyCreation(creation) -> PasskeyCreationReply {
        challenge_id: creation.challenge_id.into_inner(),
        options: creation.options,
        expires_at: creation.expires_at,
    }
    AddressChangeStarted(started) -> EmailChangeStarted {
        challenge_id: started.challenge_id.into_inner(),
        expires_at: started.expires_at,
    }
    SignInMethods(found) -> MethodsReply {
        email: found.email.address,
        email_verified: found.email.verified,
        methods: found.methods.into_iter().map(Into::into).collect(),
    }
    SignInMethod(found) -> MethodReply {
        method: found.method,
        passkey_id: (found.method == Method::Passkey).then(|| found.id.into_inner()),
        label: found.label,
        added_at: found.added_at,
        last_used_at: found.last_used_at,
    }
}

impl SessionReply {
    pub(super) fn new(session: SessionSummary, current: bool) -> Self {
        Self {
            session_id: session.session.into_inner(),
            current,
            device: session.device,
            methods: session.proofs.iter().map(|proof| proof.method).collect(),
            ip_address: session.ip_address,
            user_agent: session.user_agent,
            created_at: session.created_at,
            last_used_at: session.last_used_at,
            ends_at: session.latest_end,
        }
    }
}
