//! What a stored session is worth: whether it is live, and whether it is raised.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{types::Json, FromRow, PgConnection};
use underlay_core::{RawUuid, Uuid};

use super::settings::AccountSettings;
use super::types::{
    DeviceKind, EmailFactor, Method, SecondFactor, SecondFactorState, SessionProof, SignInPolicy,
};
use crate::session::replay::StoredRefreshToken;
use crate::session::SessionFingerprint;
use crate::AuthError;

/// Latest end of session `s`. `$n` holds the setting, in seconds, for a session
/// that stores none.
macro_rules! latest_end {
    ($setting:literal) => {
        concat!(
            "COALESCE(s.absolute_expires_at, s.created_at + make_interval(secs => ",
            $setting,
            "))"
        )
    };
}

/// Why time has ended session `s`, or null. The clock is read now, not when the
/// transaction began, because the flow may have waited for a lock.
macro_rules! over {
    ($setting:literal) => {
        concat!(
            "CASE WHEN s.refresh_token_expires_at <= clock_timestamp() THEN 'refresh_expired' WHEN ",
            crate::accounts::live::latest_end!($setting),
            " <= clock_timestamp() THEN 'absolute_timeout' ",
            "WHEN s.last_used_at + make_interval(secs => s.idle_timeout_secs) <= clock_timestamp() ",
            "THEN 'idle_timeout' END"
        )
    };
}

/// The one condition for a live session `s`. Every flow uses it.
macro_rules! live {
    ($setting:literal) => {
        concat!(
            "(s.is_active AND s.status = 'active' AND (",
            crate::accounts::live::over!($setting),
            ") IS NULL)"
        )
    };
}

pub(super) use {latest_end, live, over};

/// The columns of [`StoredSession`], from session `s`. `$2` is the setting.
macro_rules! stored_session {
    ($rest:literal) => {
        concat!(
            "SELECT s.id, s.user_id, s.roles, s.is_active AND s.status = 'active' AS open, ",
            "s.status = 'expired' AS expired, ",
            crate::accounts::live::over!("$2"),
            " AS over, ",
            crate::accounts::live::latest_end!("$2"),
            " AS latest_end, s.refresh_token_fingerprint, s.refresh_token_id, ",
            "s.refresh_token_version, s.refresh_token_expires_at, s.ip_address, s.user_agent, ",
            "s.auth_methods, COALESCE(s.authenticated_at, s.created_at) AS authenticated_at, ",
            "s.device_kind, s.created_at, s.last_used_at, clock_timestamp() AS now ",
            "FROM auth.session AS s ",
            $rest
        )
    };
}
pub(super) use stored_session;

#[derive(FromRow)]
pub(super) struct StoredSession {
    id: RawUuid,
    user_id: RawUuid,
    pub roles: Json<Vec<String>>,
    open: bool,
    expired: bool,
    pub over: Option<String>,
    pub latest_end: DateTime<Utc>,
    pub refresh_token_fingerprint: String,
    refresh_token_id: RawUuid,
    pub refresh_token_version: i32,
    refresh_token_expires_at: DateTime<Utc>,
    ip_address: Option<String>,
    user_agent: Option<String>,
    auth_methods: Value,
    pub authenticated_at: DateTime<Utc>,
    device_kind: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
    pub now: DateTime<Utc>,
}

impl StoredSession {
    /// Lock one session and read it. The flow that already has the account takes
    /// this last; refresh and signing out take nothing else.
    pub(super) async fn lock(
        conn: &mut PgConnection,
        session: Uuid,
        settings: &AccountSettings,
    ) -> Result<Option<Self>, sqlx::Error> {
        // Read after the lock is held, so nothing here is from before the wait.
        let found: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM auth.session WHERE id = $1 FOR UPDATE")
                .bind(session.into_inner())
                .fetch_optional(&mut *conn)
                .await?;
        if found.is_none() {
            return Ok(None);
        }
        Self::read(conn, session, settings).await
    }

    pub(super) async fn read(
        conn: &mut PgConnection,
        session: Uuid,
        settings: &AccountSettings,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(stored_session!("WHERE s.id = $1"))
            .bind(session.into_inner())
            .bind(settings.default_latest_end().as_secs_f64())
            .fetch_optional(conn)
            .await
    }

    pub(super) fn id(&self) -> Uuid {
        self.id.into()
    }

    pub(super) fn account(&self) -> Uuid {
        self.user_id.into()
    }

    pub(super) fn refresh_token_id(&self) -> Uuid {
        self.refresh_token_id.into()
    }

    /// Whether neither column has ended it. Time may still have.
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// Refuse a session of someone else, or one that is not live.
    pub(super) fn check_live(&self, account: Uuid) -> Result<(), AuthError> {
        if self.account() != account {
            Err(AuthError::SessionRevoked)
        } else if self.expired || (self.open && self.over.is_some()) {
            Err(AuthError::SessionExpired)
        } else if !self.open {
            Err(AuthError::SessionRevoked)
        } else {
            Ok(())
        }
    }

    pub(super) fn fingerprint(&self) -> SessionFingerprint {
        SessionFingerprint::new(self.ip_address.clone(), self.user_agent.clone())
    }

    pub(super) fn into_client(self) -> (Option<String>, Option<String>) {
        (self.ip_address, self.user_agent)
    }

    pub(super) fn refresh_token(&self) -> StoredRefreshToken<'_> {
        StoredRefreshToken {
            user_id: self.account(),
            session_id: self.id(),
            token_id: self.refresh_token_id(),
            version: self.refresh_token_version,
            fingerprint: &self.refresh_token_fingerprint,
            expires_at: self.refresh_token_expires_at,
        }
    }

    pub(super) fn refresh_token_expires_at(&self) -> DateTime<Utc> {
        self.refresh_token_expires_at
    }

    /// An unknown kind is treated as shared, which keeps less.
    pub(super) fn device(&self) -> DeviceKind {
        self.device_kind.parse().unwrap_or(DeviceKind::Shared)
    }

    /// The proofs stored. One this build does not know is left out, so it
    /// cannot raise the session.
    pub(super) fn proofs(&self) -> Vec<SessionProof> {
        self.auth_methods
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|proof| serde_json::from_value(proof.clone()).ok())
            .collect()
    }
}

/// The finished methods on an account.
#[derive(Debug, Default)]
pub(super) struct Enrolled {
    pub password: bool,
    pub authenticator: bool,
    pub passkeys: Vec<Uuid>,
    pub google: Vec<Uuid>,
}

impl Enrolled {
    pub(super) async fn read(conn: &mut PgConnection, account: Uuid) -> Result<Self, sqlx::Error> {
        let rows: Vec<(RawUuid, String)> =
            sqlx::query_as("SELECT id, type FROM auth.credential WHERE user_id = $1 AND verified")
                .bind(account.into_inner())
                .fetch_all(conn)
                .await?;
        let mut enrolled = Self::default();
        for (id, kind) in rows {
            match kind.as_str() {
                "password" => enrolled.password = true,
                "totp" => enrolled.authenticator = true,
                "passkey" => enrolled.passkeys.push(id.into()),
                "oauth_google" => enrolled.google.push(id.into()),
                _ => {}
            }
        }
        Ok(enrolled)
    }

    /// A passkey is a second factor only where the policy asks for one whatever
    /// is enrolled.
    pub(super) fn has_second_factor(&self, policy: &SignInPolicy) -> bool {
        self.authenticator || (passkey_is_second_factor(policy) && !self.passkeys.is_empty())
    }

    /// [`has_second_factor`](Self::has_second_factor) that can be used now. A passkey may
    /// be left from before the policy stopped allowing them.
    pub(super) fn can_prove_second_factor(&self, policy: &SignInPolicy) -> bool {
        self.authenticator
            || (policy.passkey && passkey_is_second_factor(policy) && !self.passkeys.is_empty())
    }

    /// Every method, one entry for each.
    pub(super) fn methods(&self) -> Vec<Method> {
        let one = |there: bool, method| there.then_some(method);
        one(self.password, Method::Password)
            .into_iter()
            .chain(one(self.authenticator, Method::Authenticator))
            .chain(self.passkeys.iter().map(|_| Method::Passkey))
            .chain(self.google.iter().map(|_| Method::Google))
            .collect()
    }

    /// Those of [`methods`](Self::methods) that are a second factor.
    pub(super) fn second_factors(&self, policy: &SignInPolicy) -> Vec<Method> {
        let mut methods = self.methods();
        methods.retain(|method| match method {
            Method::Authenticator => true,
            Method::Passkey => passkey_is_second_factor(policy),
            _ => false,
        });
        methods
    }

    /// Whether these methods together satisfy the policy, by the contract's proofs table.
    pub(super) fn have_way_in(&self, policy: &SignInPolicy) -> bool {
        if policy.passkey && !self.passkeys.is_empty() {
            return true;
        }
        let password = policy.password && self.password;
        let two_steps = match policy.second_factor {
            SecondFactor::Always => true,
            SecondFactor::WhenEnrolled => self.authenticator,
            SecondFactor::ForAreas => false,
        };
        if two_steps {
            // Google cannot carry a second step, and one emailed code is not two proofs.
            (self.authenticator && (password || policy.email_entry))
                || (password && self.accepts_email(policy))
        } else {
            password || policy.email_entry || (policy.google && !self.google.is_empty())
        }
    }

    /// Whether an emailed code stands in for this account's second factor now.
    pub(super) fn accepts_email(&self, policy: &SignInPolicy) -> bool {
        match policy.email_as_second_factor {
            EmailFactor::Never => false,
            EmailFactor::WhenNoneEnrolled => !self.has_second_factor(policy),
            EmailFactor::Always => true,
        }
    }

    /// Where a session with these proofs stands now. It is worked out on every
    /// read, so a raise lapses, or stops counting, without a write.
    pub(super) fn second_factor(
        &self,
        policy: &SignInPolicy,
        proofs: &[SessionProof],
        raise_lifetime: chrono::Duration,
        latest_end: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> SecondFactorState {
        let password = began_with_password(proofs);
        let proved_at = proofs
            .iter()
            .filter(|proof| match proof.method {
                Method::Authenticator | Method::RecoveryCode => true,
                Method::Passkey => policy.passkey && passkey_is_second_factor(policy),
                Method::EmailCode => password && self.accepts_email(policy),
                Method::Password | Method::Google => false,
            })
            .map(|proof| proof.at)
            .max();
        SecondFactorState {
            enrolled: self.has_second_factor(policy),
            proved_at,
            raised_until: proved_at
                .and_then(|at| at.checked_add_signed(raise_lifetime))
                .map(|until| until.min(latest_end))
                .filter(|until| *until > now),
        }
    }
}

pub(super) fn began_with_password(proofs: &[SessionProof]) -> bool {
    proofs.iter().any(|proof| proof.method == Method::Password)
}

pub(super) fn passkey_is_second_factor(policy: &SignInPolicy) -> bool {
    matches!(
        policy.second_factor,
        SecondFactor::Always | SecondFactor::ForAreas
    )
}
