use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use underlay_core::{RawUuid, Uuid};

use super::authenticator::AuthenticatorParts;
use super::codes::CodeParts;
use super::factor_setup::Adding;
use super::google::GoogleParts;
use super::live::StoredSession;
use super::policy::policy_for_roles;
use super::product::AccountProduct;
use super::refusal::{refused, Stop};
use super::settings::{AccountSettings, CodeSettings, SettingsError};
use super::types::{DeviceKind, FlowError, SignInPolicy};
use crate::jwt::JwtService;
#[cfg(feature = "password-hibp")]
use crate::password::HibpRangeClient;
use crate::webauthn::WebAuthnService;
use crate::{AuthError, AuthProvider, AuthResult, Principal, RoleSet};

const READ_COMMITTED: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// Whole account flows for one product. Build it once at start-up.
pub struct Accounts<P> {
    pub(super) pool: PgPool,
    pub(super) jwt: JwtService,
    pub(super) product: Arc<P>,
    pub(super) settings: AccountSettings,
    /// Set by [`with_mailer`](Self::with_mailer).
    pub(super) codes: Option<Arc<CodeParts>>,
    /// Set by [`with_authenticator`](Self::with_authenticator).
    pub(super) authenticator: Option<Arc<AuthenticatorParts>>,
    /// Set by [`with_passkeys`](Self::with_passkeys).
    pub(super) passkeys: Option<Arc<WebAuthnService>>,
    /// Set by [`with_google`](Self::with_google).
    pub(super) google: Option<Arc<GoogleParts>>,
    /// Set by [`with_breached_passwords`](Self::with_breached_passwords).
    #[cfg(feature = "password-hibp")]
    pub(super) breached: Option<Arc<dyn HibpRangeClient>>,
}

impl<P> Clone for Accounts<P> {
    fn clone(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            jwt: self.jwt.clone(),
            product: Arc::clone(&self.product),
            settings: self.settings.clone(),
            codes: self.codes.clone(),
            authenticator: self.authenticator.clone(),
            passkeys: self.passkeys.clone(),
            google: self.google.clone(),
            #[cfg(feature = "password-hibp")]
            breached: self.breached.clone(),
        }
    }
}

/// The transaction a session starts or is raised in, from [`Accounts::begin`].
///
/// Use it as a connection for the product's own statements. It rolls back when
/// dropped. It has its own type so that it is always the outermost transaction,
/// and Read Committed: tokens leave only after the real commit, and the session
/// limit counts what other sign-ins have committed.
#[derive(Debug)]
pub struct AccountTx {
    tx: Transaction<'static, Postgres>,
    /// The second factor this transaction may store. It is kept here so that it goes
    /// when the transaction does.
    pub(super) adding: Option<Adding>,
}

impl AccountTx {
    pub(super) async fn commit(self) -> Result<(), Stop> {
        Ok(self.tx.commit().await?)
    }

    /// Adding a second factor has its own last step, which tells the person.
    pub(super) fn check_not_adding(&self) -> Result<(), FlowError> {
        if self.adding.is_none() {
            Ok(())
        } else {
            Err(FlowError::Unavailable(AuthError::Internal(
                "finish adding a second factor with `second_factor_added`".into(),
            )))
        }
    }
}

impl Deref for AccountTx {
    type Target = PgConnection;

    fn deref(&self) -> &PgConnection {
        &self.tx
    }
}

impl DerefMut for AccountTx {
    fn deref_mut(&mut self) -> &mut PgConnection {
        &mut self.tx
    }
}

/// A live session, as an access token leads to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSession {
    pub account: Uuid,
    pub session: Uuid,
    /// From the session row, so a change picked up by a refresh reaches every tab.
    pub roles: Vec<String>,
    pub device: DeviceKind,
    /// The last full sign-in or raise.
    pub authenticated_at: DateTime<Utc>,
}

/// An account row, locked.
pub(super) struct LockedAccount {
    pub id: Uuid,
    status: String,
    suspension_reason: Option<String>,
    pub security_version: i32,
    /// Folded.
    pub address: String,
    pub address_verified: bool,
    /// Seconds until lockout ends, if it is on.
    pub locked_out: Option<f64>,
    /// Whether the set-up window is open.
    pub setup_open: bool,
    /// The database's clock, after the lock was held.
    pub now: DateTime<Utc>,
}

/// Lock accounts in ID order, and return those that exist.
///
/// Call it first in a transaction that will claim a challenge and then start or
/// raise a session, or that changes an account, before touching any other row.
///
/// # Errors
///
/// [`AuthError::Internal`] if storage fails.
pub async fn lock_accounts(conn: &mut PgConnection, accounts: &[Uuid]) -> AuthResult<Vec<Uuid>> {
    lock_rows(conn, accounts)
        .await
        .map_err(|e| AuthError::Internal(format!("could not lock accounts: {e}")))
}

/// [`lock_accounts`] with the storage error kept, so a flow can tell a deadlock.
pub(super) async fn lock_rows(
    conn: &mut PgConnection,
    accounts: &[Uuid],
) -> Result<Vec<Uuid>, sqlx::Error> {
    let ids: Vec<RawUuid> = accounts.iter().copied().map(Uuid::into_inner).collect();
    let locked: Vec<RawUuid> = sqlx::query_scalar(
        "SELECT id FROM auth.users WHERE id = ANY ($1) ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(ids)
    .fetch_all(conn)
    .await?;
    Ok(locked.into_iter().map(Uuid::from).collect())
}

/// Note that an account was used at `now`, at most once an hour. Call it in the
/// transaction that starts or renews a session.
///
/// A refresh has locked the session and not the account, so this must not wait for the
/// account: that is the wrong [lock order](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/030-auth-and-session-systems.md#lock-order).
/// If another flow has it, the next refresh notes it instead.
pub(super) async fn note_active(
    conn: &mut PgConnection,
    account: Uuid,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE auth.users SET last_active_at = $2 WHERE id = ( \
             SELECT id FROM auth.users WHERE id = $1 \
                 AND (last_active_at IS NULL OR last_active_at <= $2 - interval '1 hour') \
             FOR NO KEY UPDATE SKIP LOCKED)",
    )
    .bind(account.into_inner())
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

impl<P: AccountProduct> Accounts<P> {
    /// # Errors
    ///
    /// [`SettingsError`] if a setting is outside its limits. Stop start-up on it.
    pub fn new(
        pool: PgPool,
        jwt: JwtService,
        product: P,
        settings: AccountSettings,
    ) -> Result<Self, SettingsError> {
        settings.check(jwt.config().access_token_lifetime())?;
        Ok(Self {
            pool,
            jwt,
            product: Arc::new(product),
            settings,
            codes: None,
            authenticator: None,
            passkeys: None,
            google: None,
            #[cfg(feature = "password-hibp")]
            breached: None,
        })
    }

    pub fn product(&self) -> &P {
        &self.product
    }

    /// Open a transaction for [`start_session`](Self::start_session) or
    /// [`raise_session`](Self::raise_session).
    ///
    /// # Errors
    ///
    /// [`FlowError::Unavailable`] if storage fails.
    pub async fn begin(&self) -> Result<AccountTx, FlowError> {
        self.open().await.map_err(FlowError::from)
    }

    pub(super) async fn open(&self) -> Result<AccountTx, Stop> {
        Ok(AccountTx {
            tx: self.pool.begin_with(READ_COMMITTED).await?,
            adding: None,
        })
    }

    /// Check an access token against its stored session.
    ///
    /// It works until it expires or the session is no longer live. A later
    /// refresh does not end it.
    ///
    /// # Errors
    ///
    /// The session and token refusals, or [`FlowError::Unavailable`].
    pub async fn authenticate(&self, access_token: &str) -> Result<AccountSession, FlowError> {
        self.access(access_token)
            .await
            .map_err(|error| FlowError::from(Stop::from(error)))
    }

    async fn access(&self, access_token: &str) -> AuthResult<AccountSession> {
        let claims = self.jwt.verify_access_token(access_token)?;
        let storage = |e: sqlx::Error| AuthError::Internal(format!("session read failed: {e}"));
        let mut conn = self.pool.acquire().await.map_err(storage)?;
        let session = StoredSession::read(&mut conn, claims.session_id, &self.settings)
            .await
            .map_err(storage)?
            .ok_or(AuthError::SessionRevoked)?;
        session.check_live(claims.common.subject)?;
        Ok(AccountSession {
            account: session.account(),
            session: session.id(),
            device: session.device(),
            authenticated_at: session.authenticated_at,
            roles: session.roles.0,
        })
    }

    /// When somebody last used an account: started a session, or refreshed or raised one.
    ///
    /// It is noted at most once an hour, and stays when sessions end or are cleaned up.
    /// `None` means not since migration `0007`.
    ///
    /// # Errors
    ///
    /// `auth.user_not_found`, or [`FlowError::Unavailable`].
    pub async fn last_active_at(&self, account: Uuid) -> Result<Option<DateTime<Utc>>, FlowError> {
        let found: Option<Option<DateTime<Utc>>> =
            sqlx::query_scalar("SELECT last_active_at FROM auth.users WHERE id = $1")
                .bind(account.into_inner())
                .fetch_optional(&self.pool)
                .await
                .map_err(Stop::from)?;
        found.ok_or_else(|| refused("auth.user_not_found", "account_missing"))
    }

    /// The product's roles for an account, and the policy they combine to.
    pub(super) async fn policy(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
    ) -> Result<(Vec<String>, SignInPolicy), FlowError> {
        let roles = self
            .product
            .roles(conn, account)
            .await
            .map_err(FlowError::Unavailable)?;
        let policy = self.policy_of(&roles);
        Ok((roles, policy))
    }

    pub(super) fn policy_of(&self, roles: &[String]) -> SignInPolicy {
        policy_for_roles(&*self.product, roles)
    }
}

/// Lets the shared extractors use these sessions.
#[async_trait]
impl<P: AccountProduct> AuthProvider for Accounts<P> {
    async fn authenticate_bearer(&self, bearer_token: &str) -> AuthResult<Principal> {
        let session = self.access(bearer_token).await?;
        Ok(Principal {
            user_id: session.account,
            roles: RoleSet::new(session.roles),
        })
    }
}

impl LockedAccount {
    /// What a challenge stores of it.
    pub(super) fn version(&self) -> Option<(Uuid, i32)> {
        Some((self.id, self.security_version))
    }

    pub(super) async fn lock(
        conn: &mut PgConnection,
        account: Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        let found: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM auth.users WHERE id = $1 FOR NO KEY UPDATE")
                .bind(account.into_inner())
                .fetch_optional(&mut *conn)
                .await?;
        if found.is_none() {
            return Ok(None);
        }
        let (
            status,
            suspension_reason,
            security_version,
            address,
            address_verified,
            locked_out,
            setup_open,
            now,
        ) = sqlx::query_as(
            r#"
            SELECT status, suspension_reason, security_version,
                   lower(btrim(email) COLLATE "C"), email_verified_at IS NOT NULL,
                   CASE WHEN lockout_until > clock_timestamp()
                        THEN EXTRACT(EPOCH FROM lockout_until - clock_timestamp())::float8 END,
                   COALESCE(factor_setup_until > clock_timestamp(), FALSE),
                   clock_timestamp()
            FROM auth.users WHERE id = $1
            "#,
        )
        .bind(account.into_inner())
        .fetch_one(&mut *conn)
        .await?;
        Ok(Some(Self {
            id: account,
            status,
            suspension_reason,
            security_version,
            address,
            address_verified,
            locked_out,
            setup_open,
            now,
        }))
    }

    pub(super) fn check_status(&self) -> Result<(), (&'static str, &'static str)> {
        account_status(&self.status)
    }

    /// As [`check_status`](Self::check_status), but a reset may go ahead on a
    /// suspension it is allowed to lift.
    pub(super) fn check_may_reset(
        &self,
        settings: &CodeSettings,
    ) -> Result<(), (&'static str, &'static str)> {
        let lifts = self.status == "suspended"
            && self
                .suspension_reason
                .as_ref()
                .is_some_and(|reason| settings.reset_lifts.contains(reason));
        if lifts {
            Ok(())
        } else {
            self.check_status()
        }
    }
}

/// Only `active` may sign in or stay signed in. The refusal's code and reason.
pub(super) fn account_status(status: &str) -> Result<(), (&'static str, &'static str)> {
    match status {
        "active" => Ok(()),
        "suspended" => Err(("auth.account_suspended", "account_suspended")),
        "deleted" => Err(("auth.account_deleted", "account_deleted")),
        _ => Err(("auth.unauthorized", "account_status_unknown")),
    }
}

pub(super) fn refuse_status((code, reason): (&'static str, &'static str)) -> FlowError {
    refused(code, reason)
}
