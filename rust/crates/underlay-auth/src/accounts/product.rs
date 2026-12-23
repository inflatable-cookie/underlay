use async_trait::async_trait;
use serde::de::DeserializeOwned;
use sqlx::PgConnection;
use underlay_core::Uuid;

use super::types::{
    AccountEvent, ProductRefusal, ProvedIdentity, SecurityAlert, SignInPolicy, SignedInEvent,
};
use crate::AuthResult;

/// What the product supplies. `conn` is the flow's open transaction: use it for
/// the product's own rows, and do not commit it, call out over the network or
/// lock another account.
#[async_trait]
pub trait AccountProduct: Send + Sync + 'static {
    /// The product's sign-up answers: age, terms, invitation code.
    type SignUp: DeserializeOwned + Send + Sync;

    /// Current roles, read from storage. If accounts can have no role, return a
    /// named base role instead of an empty list.
    ///
    /// Called with the account row locked, except by a refresh and the area
    /// check. Do not lock anything here: changing a role ends the account's
    /// sessions, which is what keeps an unlocked read safe.
    async fn roles(&self, conn: &mut PgConnection, account: Uuid) -> AuthResult<Vec<String>>;

    /// Rules for one role, or `None` if the product does not know it. Pure.
    /// Underlay combines the answers.
    fn policy_for(&self, role: &str) -> Option<SignInPolicy>;

    /// The address is already proved, and has no account. Refuse with the product's
    /// own code. A refusal leaves the emailed code usable, so the person can answer
    /// and try again.
    ///
    /// Only read here, or lock the product's own rows. `created` writes. This can run
    /// again in the same request.
    async fn may_create(
        &self,
        conn: &mut PgConnection,
        who: &ProvedIdentity,
        answers: Option<&Self::SignUp>,
    ) -> Result<(), ProductRefusal>;

    /// Fill product columns, profile and events, and give the account its roles: the
    /// sign-in goes on under their policy. An error undoes the account.
    async fn created(
        &self,
        conn: &mut PgConnection,
        account: Uuid,
        who: &ProvedIdentity,
        answers: Option<&Self::SignUp>,
    ) -> AuthResult<()>;

    /// Every new session. For evidence and funnel rows. An error undoes the sign-in.
    async fn signed_in(&self, conn: &mut PgConnection, event: &SignedInEvent) -> AuthResult<()> {
        let _ = (conn, event);
        Ok(())
    }

    /// Method added or removed, password or address changed, session raised, or
    /// sessions ended by their owner. For audit rows. An error undoes the change.
    async fn changed(&self, conn: &mut PgConnection, event: &AccountEvent) -> AuthResult<()> {
        let _ = (conn, event);
        Ok(())
    }

    /// A security alert was stored. For audit rows, and rows that tell staff. It runs
    /// after the reply. An error undoes what this wrote and is logged. The alert stays.
    async fn security_alert(
        &self,
        conn: &mut PgConnection,
        alert: &SecurityAlert,
    ) -> AuthResult<()> {
        let _ = (conn, alert);
        Ok(())
    }
}
