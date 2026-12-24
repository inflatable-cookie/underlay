//! Axum handlers for the account flows, behind the `accounts-http` feature.
//!
//! Each handler reads a request, calls one method of [`Accounts`] and writes the reply.
//! Mount the ones you want at your own paths, with [`AccountsHttp`] as the state:
//!
//! ```rust,ignore
//! let web = AccountsHttp::new(accounts, AuthCookieConfig::default())?;
//! let routes = Router::new()
//!     .route("/v1/auth/csrf", get(http::csrf_token::<Acme>))
//!     .route("/v1/auth/entry", post(http::email_entry_start::<Acme>))
//!     .route("/v1/auth/entry/finish", post(http::email_entry_finish::<Acme>))
//!     .route("/v1/auth/refresh", post(http::refresh::<Acme>))
//!     .route("/v1/auth/logout", post(http::sign_out::<Acme>))
//!     .with_state(web);
//! ```
//!
//! What the app adds around them, as layers:
//!
//! - CORS that allows credentials, `x-csrf-token`, `x-auth-token-mode` and `if-match`, and
//!   exposes `etag` and `retry-after`, if its pages are on another origin.
//! - `Extension(TrustedProxyConfig)` behind a proxy, and `ConnectInfo`. A request whose IP
//!   nobody can tell is limited strictly, and raises an alert.
//! - `Extension(DeviceKind::Shared)` on the requests of a device several people use. It
//!   shortens the sessions they start, and their cookies go when the browser closes.
//! - `Extension(`[`Renames`]`)` on a route whose old clients know other error codes.
//!
//! The refresh token goes only in an `HttpOnly` cookie, unless a client that is not a
//! browser asks for it with `X-Auth-Token-Mode: body`. Handlers that use the cookie check
//! the CSRF token themselves. Mount [`refresh`] and [`sign_out`] under the cookie path
//! of the [`AuthCookieConfig`]. Mount the Google handlers on the API host: when cookies
//! are secure their cookie is a `__Host-` cookie with `Path=/` and no `Domain`, so no
//! proxy needs to rewrite cookie paths or domains for it.

mod account;
mod google;
mod refusal;
mod request;
mod session;
mod sign_in;
mod types;

pub use account::*;
pub use google::*;
pub use refusal::{Rename, Renames};
pub use request::{Call, InSession, JsonBody};
pub use session::*;
pub use sign_in::*;
pub use types::*;

use async_trait::async_trait;
use serde::Serialize;
use underlay_core::Uuid;
use underlay_http::{AuthCookieConfig, AuthCookieError};

use super::{AccountProduct, Accounts, AuthOutcome};
use crate::AuthResult;

/// What the handlers need. Build it once at start-up.
pub struct AccountsHttp<P> {
    accounts: Accounts<P>,
    cookies: AuthCookieConfig,
}

impl<P> Clone for AccountsHttp<P> {
    fn clone(&self) -> Self {
        Self {
            accounts: self.accounts.clone(),
            cookies: self.cookies.clone(),
        }
    }
}

impl<P> AccountsHttp<P> {
    /// The refresh cookie lasts as long as its token does, whatever `cookies` says.
    ///
    /// # Errors
    ///
    /// [`AuthCookieError`] if the cookies could not be set. Stop start-up on it.
    pub fn new(accounts: Accounts<P>, cookies: AuthCookieConfig) -> Result<Self, AuthCookieError> {
        cookies.validate()?;
        Ok(Self { accounts, cookies })
    }

    /// The flows themselves, for the app's own handlers.
    pub fn accounts(&self) -> &Accounts<P> {
        &self.accounts
    }
}

/// The app's own fields in a signed-in reply. An app with none writes
/// `impl SignedInFields for Acme { type Fields = NoFields; }`.
#[async_trait]
pub trait SignedInFields: AccountProduct {
    /// They sit beside the shared ones, so give them other names.
    type Fields: Serialize + Default + Send;

    /// Called after the session has started or been renewed. An error loses the reply but
    /// not the session, so leave out what cannot be read.
    ///
    /// # Errors
    ///
    /// The person gets `auth.internal`.
    async fn fields(&self, session: &SessionOf<'_>) -> AuthResult<Self::Fields> {
        let _ = session;
        Ok(Self::Fields::default())
    }
}

/// Whose reply the app is adding to.
#[derive(Debug, Clone, Copy)]
pub struct SessionOf<'a> {
    pub account: Uuid,
    pub session: Uuid,
    pub roles: &'a [String],
    /// `None` for a refresh or a raise.
    pub auth_outcome: Option<AuthOutcome>,
}
