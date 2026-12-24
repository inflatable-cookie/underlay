//! Acme's glue between the account tests and the shared scripted Google.

use super::code_tests::{me, Mailbox};
use super::email_entry_tests::{whole, KEY};
use super::session_tests::*;
use super::*;
use crate::testing::ScriptedGoogle;
use crate::SecretCipher;

pub(super) use crate::testing::Back;
pub(super) use crate::testing::{elsewhere, workspace, GooglePerson, ScriptedGoogle as Google};

pub(super) const CLIENT_SECRET: &str = crate::testing::CLIENT_SECRET;
pub(super) const REDIRECT: &str = "https://acme.example/google";

impl ScriptedGoogle {
    /// Let these flows use it.
    pub(super) fn serves(&self, accounts: Accounts<Acme>) -> Accounts<Acme> {
        let cipher = SecretCipher::from_key_string("KEY", KEY).unwrap();
        accounts.with_google(self.service(), cipher)
    }

    /// Start in a browser of its own, and agree.
    pub(super) async fn visit(&self, accounts: &Accounts<Acme>, who: &GooglePerson) -> Back {
        let start = accounts.google_start(me(), None).await;
        self.agree_start(&start.unwrap(), who)
    }

    /// The whole way through, for someone who answers Acme's questions.
    pub(super) async fn sign_in(
        &self,
        accounts: &Accounts<Acme>,
        who: &GooglePerson,
    ) -> Result<SignIn, FlowError> {
        finish(accounts, &self.visit(accounts, who).await).await
    }
}

pub(super) async fn finish(accounts: &Accounts<Acme>, back: &Back) -> Result<SignIn, FlowError> {
    let answers = Answers::default();
    accounts
        .google_finish(me(), &back.callback(), Some(&answers))
        .await
}

/// The flows with a mailbox, an authenticator key and Google.
pub(super) async fn with_google(world: &World) -> (Accounts<Acme>, Mailbox, Google) {
    let google = Google::start(REDIRECT).await;
    let (accounts, mail) = whole(world.accounts.clone());
    (google.serves(accounts), mail, google)
}
