//! What an account signs in with, for the person's own list.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use underlay_core::{RawUuid, Uuid};

use super::product::AccountProduct;
use super::refusal::{refused, Stop};
use super::service::Accounts;
use super::types::{AccountEmail, FlowError, Method};

/// An account's address and finished sign-in methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInMethods {
    pub email: AccountEmail,
    /// The version of the account row. [`Accounts::change_email_start`] takes it back.
    pub updated_at: DateTime<Utc>,
    /// Oldest first.
    pub methods: Vec<SignInMethod>,
}

/// One of them. It holds no secret, hash or WebAuthn credential ID,
/// and the label is not printed.
#[derive(Clone, PartialEq, Eq)]
pub struct SignInMethod {
    /// The ID of its row, which renames or removes a passkey.
    pub id: Uuid,
    pub method: Method,
    /// The person's name for a passkey, or the address of a Google account.
    pub label: Option<String>,
    pub added_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for SignInMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignInMethod")
            .field("id", &self.id)
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

impl AccountEmail {
    pub(super) async fn read(conn: &mut PgConnection, account: Uuid) -> Result<Self, sqlx::Error> {
        let (address, verified) = sqlx::query_as(
            "SELECT email, email_verified_at IS NOT NULL FROM auth.users WHERE id = $1",
        )
        .bind(account.into_inner())
        .fetch_one(conn)
        .await?;
        Ok(Self { address, verified })
    }
}

impl<P: AccountProduct> Accounts<P> {
    /// An account's address and sign-in methods.
    ///
    /// # Errors
    ///
    /// `auth.user_not_found`, or [`FlowError::Unavailable`].
    pub async fn sign_in_methods(&self, account: Uuid) -> Result<SignInMethods, FlowError> {
        type Row = (
            RawUuid,
            String,
            Option<String>,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
        );
        // The version first: a change in between makes it old, and the person reads again.
        let found: Option<(String, bool, DateTime<Utc>, Option<String>)> = sqlx::query_as(
            "SELECT email, email_verified_at IS NOT NULL, updated_at, provider_verified_email \
             FROM auth.users WHERE id = $1",
        )
        .bind(account.into_inner())
        .fetch_optional(&self.pool)
        .await
        .map_err(Stop::from)?;
        let Some((address, verified, updated_at, google)) = found else {
            return Err(refused("auth.user_not_found", "account_missing"));
        };
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, type, display_name, created_at, last_used_at FROM auth.credential \
             WHERE user_id = $1 AND verified ORDER BY created_at, id",
        )
        .bind(account.into_inner())
        .fetch_all(&self.pool)
        .await
        .map_err(Stop::from)?;
        let method = |(id, kind, name, added_at, last_used_at): Row| {
            let method = kind.parse().ok()?;
            let label = match method {
                Method::Passkey => name,
                Method::Google => self.google_address(account, google.as_deref()),
                _ => None,
            };
            Some(SignInMethod {
                id: id.into(),
                method,
                label,
                added_at,
                last_used_at,
            })
        };
        Ok(SignInMethods {
            email: AccountEmail { address, verified },
            updated_at,
            methods: rows.into_iter().filter_map(method).collect(),
        })
    }

    /// One that cannot be read only loses its label, so the person can still remove it.
    fn google_address(&self, account: Uuid, stored: Option<&str>) -> Option<String> {
        let opened = self.google.as_ref()?.open_address(stored?);
        opened.unwrap_or_else(|error| {
            tracing::error!(user_id = %account, %error, "a Google address could not be read");
            None
        })
    }
}
