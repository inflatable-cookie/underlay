use std::{fmt, net::IpAddr, num::NonZeroU32, str::FromStr, time::Duration};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use underlay_core::Uuid;

use crate::session::Tokens;
use crate::AuthError;

/// A stored word this build does not know. Treat it as the strictest case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownStoredValue(pub String);

impl fmt::Display for UnknownStoredValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown stored value `{}`", self.0)
    }
}

impl std::error::Error for UnknownStoredValue {}

macro_rules! stored_text {
    ($type:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $type {
            /// The text stored in the database.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl FromStr for $type {
            type Err = UnknownStoredValue;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($text => Ok(Self::$variant),)+
                    other => Err(UnknownStoredValue(other.to_string())),
                }
            }
        }
    };
}

/// Something a person can prove who they are with.
///
/// Stored in `auth.session.auth_methods` and `auth.verification_session.method`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = SignInMethodKind))]
#[non_exhaustive]
pub enum Method {
    #[serde(rename = "password")]
    Password,
    #[serde(rename = "email_totp")]
    EmailCode,
    #[serde(rename = "totp")]
    Authenticator,
    #[serde(rename = "recovery_code")]
    RecoveryCode,
    #[serde(rename = "passkey")]
    Passkey,
    #[serde(rename = "oauth_google")]
    Google,
}

stored_text!(Method {
    Password => "password",
    EmailCode => "email_totp",
    Authenticator => "totp",
    RecoveryCode => "recovery_code",
    Passkey => "passkey",
    Google => "oauth_google",
});

/// One entry of `auth.session.auth_methods`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProof {
    pub method: Method,
    pub at: DateTime<Utc>,
}

/// Stored in `auth.session.device_kind`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    #[default]
    Personal,
    Shared,
}

stored_text!(DeviceKind {
    Personal => "personal",
    Shared => "shared",
});

/// A product's own purpose, always stored as `product.<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProductPurpose(String);

impl ProductPurpose {
    /// `None` unless `value` is `product.` followed by a name.
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        value
            .strip_prefix("product.")
            .is_some_and(|name| !name.trim().is_empty())
            .then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a code or action proof is for. Each purpose allows one action.
///
/// Stored in `auth.email_code.purpose` and `auth.verification_session.purpose`.
/// `sensitive_action` is deliberately not one of them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Purpose {
    Entry,
    GoogleConfirm,
    /// Proves an address for optional mail, and nothing about an account.
    ContactConfirm,
    Login,
    EmailVerify,
    EmailNewAddress,
    PasswordReset,
    PasswordSet,
    PasswordChange,
    EmailChange,
    PasskeyAdd,
    AuthenticatorAdd,
    GoogleAdd,
    PasskeyRemove,
    AuthenticatorRemove,
    GoogleRemove,
    Product(ProductPurpose),
}

impl Purpose {
    /// The text stored in the database.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Entry => "entry",
            Self::GoogleConfirm => "google_confirm",
            Self::ContactConfirm => "contact_confirm",
            Self::Login => "login",
            Self::EmailVerify => "email_verify",
            Self::EmailNewAddress => "email_new_address",
            Self::PasswordReset => "password_reset",
            Self::PasswordSet => "password_set",
            Self::PasswordChange => "password_change",
            Self::EmailChange => "email_change",
            Self::PasskeyAdd => "passkey_add",
            Self::AuthenticatorAdd => "authenticator_add",
            Self::GoogleAdd => "google_add",
            Self::PasskeyRemove => "passkey_remove",
            Self::AuthenticatorRemove => "authenticator_remove",
            Self::GoogleRemove => "google_remove",
            Self::Product(purpose) => purpose.as_str(),
        }
    }

    /// Whether its codes go to an address and name no account.
    pub(super) fn names_no_account(&self) -> bool {
        matches!(
            self,
            Self::Entry | Self::GoogleConfirm | Self::ContactConfirm
        )
    }

    /// Whether proving it in a session gives an action proof. A reset gives one
    /// too, but by its own way and without a session.
    pub(super) fn is_action(&self) -> bool {
        !self.names_no_account()
            && !matches!(
                self,
                Self::Login | Self::EmailVerify | Self::EmailNewAddress | Self::PasswordReset
            )
    }
}

impl FromStr for Purpose {
    type Err = UnknownStoredValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(match value {
            "entry" => Self::Entry,
            "google_confirm" => Self::GoogleConfirm,
            "contact_confirm" => Self::ContactConfirm,
            "login" => Self::Login,
            "email_verify" => Self::EmailVerify,
            "email_new_address" => Self::EmailNewAddress,
            "password_reset" => Self::PasswordReset,
            "password_set" => Self::PasswordSet,
            "password_change" => Self::PasswordChange,
            "email_change" => Self::EmailChange,
            "passkey_add" => Self::PasskeyAdd,
            "authenticator_add" => Self::AuthenticatorAdd,
            "google_add" => Self::GoogleAdd,
            "passkey_remove" => Self::PasskeyRemove,
            "authenticator_remove" => Self::AuthenticatorRemove,
            "google_remove" => Self::GoogleRemove,
            other => {
                return ProductPurpose::new(other)
                    .map(Self::Product)
                    .ok_or_else(|| UnknownStoredValue(other.to_string()))
            }
        })
    }
}

/// Who is asking. Every event a request causes carries it.
#[derive(Debug, Clone)]
pub struct Caller {
    pub request_id: String,
    /// Already resolved. `None` is limited strictly.
    pub ip: Option<IpAddr>,
    pub user_agent: Option<String>,
    /// Needed for passkeys.
    pub origin: Option<String>,
    pub device: DeviceKind,
}

/// An address someone has just proved is theirs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvedIdentity {
    pub email: String,
    pub method: Method,
    /// From Google. A suggestion, not proved.
    pub display_name: Option<String>,
}

/// What a [`SecurityAlert`] is about.
///
/// Stored in `auth.security_alert_event.alert_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SecurityAlertKind {
    /// Many failed password sign-ins from one source.
    FailuresFromIp,
    /// Failed password sign-ins at many accounts from one source.
    ManyAccountsFromIp,
    /// Someone has the password of a suspended account.
    SuspendedAccountPassword,
    /// Requests arrive with no IP address, so the app is not resolving them.
    NoIpAddress,
}

stored_text!(SecurityAlertKind {
    FailuresFromIp => "login_failures_from_ip",
    ManyAccountsFromIp => "multi_account_failures_from_ip",
    SuspendedAccountPassword => "suspended_account_password",
    NoIpAddress => "requests_without_ip",
});

/// An alert that has been stored. The same one is not stored again for half an hour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityAlert {
    pub id: Uuid,
    pub kind: SecurityAlertKind,
    /// The IP (or IPv6 /64) or the account ID it is about. Empty if neither.
    pub scope_key: String,
    pub ip: Option<IpAddr>,
    /// Since `window_started_at`.
    pub failed_attempts: i64,
    pub distinct_accounts: i64,
    pub window_started_at: DateTime<Utc>,
    pub window_ended_at: DateTime<Utc>,
}

/// Whether a sign-in created the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AuthOutcome {
    Signup,
    Signin,
}

/// A new session, as the product hears about it.
#[derive(Debug, Clone)]
pub struct SignedInEvent {
    pub caller: Caller,
    pub account: Uuid,
    pub session: Uuid,
    pub methods: Vec<Method>,
    pub auth_outcome: AuthOutcome,
    /// The emailed code used, if any.
    pub email_code: Option<Uuid>,
}

/// A change to an account, as the product hears about it.
#[derive(Debug, Clone)]
pub struct AccountEvent {
    pub caller: Caller,
    pub account: Uuid,
    pub change: AccountChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AccountChange {
    MethodAdded(Method),
    MethodRemoved(Method),
    PasswordChanged,
    EmailChanged { old: String, new: String },
    Raised { session: Uuid, method: Method },
    SessionsEnded { sessions: Vec<Uuid>, reason: String },
}

/// When a second factor is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondFactor {
    /// At sign-in, once an authenticator is on.
    WhenEnrolled,
    /// At every sign-in.
    Always,
    /// Never at sign-in. The product's areas stay closed until it is proved.
    ForAreas,
}

/// When a first second factor can be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactorSetup {
    /// Only while the set-up window is open.
    WhileOpen,
    /// From any fresh sign-in.
    AnyTime,
}

/// When an emailed code counts as the second factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailFactor {
    Never,
    WhenNoneEnrolled,
    Always,
}

/// The product's sign-in rules for one role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInPolicy {
    pub password: bool,
    pub passkey: bool,
    pub email_entry: bool,
    pub google: bool,
    pub second_factor: SecondFactor,
    pub factor_setup: FactorSetup,
    pub email_as_second_factor: EmailFactor,
    pub change_own_email: bool,
    /// `None` is no limit.
    pub session_limit: Option<NonZeroU32>,
}

impl Default for SignInPolicy {
    /// The strictest policy, used for an unknown role or none.
    fn default() -> Self {
        Self {
            password: true,
            passkey: true,
            email_entry: false,
            google: false,
            second_factor: SecondFactor::Always,
            factor_setup: FactorSetup::WhileOpen,
            email_as_second_factor: EmailFactor::Never,
            change_own_email: false,
            session_limit: NonZeroU32::new(2),
        }
    }
}

/// How a sign-in attempt that was not refused ended.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // One is made per sign-in and read at once.
pub enum SignIn {
    Done(SignedIn),
    NeedsSecondFactor(PendingLogin),
    /// The account must have a second factor and has none. Nobody is signed in until
    /// one is added.
    NeedsFactorSetup(PendingSetup),
    /// Google only.
    NeedsEmailCode(PendingCode),
}

/// A sign-in waiting for its second factor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLogin {
    /// The challenge to answer.
    pub login_state_id: Uuid,
    /// `Authenticator` takes a recovery code too. `EmailCode` alone means that a code
    /// has been sent. Beside `Authenticator`, it has to be asked for.
    pub choices: Vec<Method>,
}

/// A sign-in waiting for a first second factor to be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSetup {
    pub setup_state_id: Uuid,
}

/// A sign-in waiting for an emailed code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCode {
    pub attempt_id: Uuid,
}

/// An account's address, for its owner. The address is not printed.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountEmail {
    pub address: String,
    pub verified: bool,
}

impl std::fmt::Debug for AccountEmail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountEmail")
            .field("verified", &self.verified)
            .finish_non_exhaustive()
    }
}

/// A session that has just started. `tokens` is redacted when printed.
#[derive(Debug, Clone)]
pub struct SignedIn {
    pub account: Uuid,
    pub email: AccountEmail,
    pub session: Uuid,
    pub tokens: Tokens,
    pub access_token_expires_at: DateTime<Utc>,
    /// When the session ends if nobody refreshes it.
    pub refresh_token_expires_at: DateTime<Utc>,
    pub roles: Vec<String>,
    pub device: DeviceKind,
    pub second_factor: SecondFactorState,
    /// Every proof this sign-in used.
    pub methods: Vec<Method>,
    pub auth_outcome: AuthOutcome,
    /// The emailed code used, if any.
    pub email_code: Option<Uuid>,
    pub first_proof: Option<FirstProof>,
}

/// Where an account and session stand on the second factor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondFactorState {
    pub enrolled: bool,
    /// When this session last proved it.
    pub proved_at: Option<DateTime<Utc>>,
    /// When the raise lapses. `None` is a basic session.
    pub raised_until: Option<DateTime<Utc>>,
}

/// What proving an address for the first time did to the account's methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstProof {
    pub removed: Vec<Method>,
    /// Second factors, which a first proof never removes.
    pub kept: Vec<Method>,
}

/// Why a flow did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowError {
    Refused(Refusal),
    Product(ProductRefusal),
    /// The message could not be sent.
    NotSent,
    /// Storage or a provider failed.
    Unavailable(AuthError),
}

/// A shared refusal. `reason` is for logs and is never sent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Refusal {
    pub code: &'static str,
    pub reason: &'static str,
    pub http_status: u16,
    pub retry_after: Option<Duration>,
}

/// A refusal in the product's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductRefusal {
    pub code: String,
    pub http_status: u16,
    pub message: String,
}
