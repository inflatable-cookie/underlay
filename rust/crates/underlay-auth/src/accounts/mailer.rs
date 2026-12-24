//! Handing codes and notices to the product's sender.

use std::{fmt, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use tokio::sync::watch;
use underlay_core::Uuid;

use super::types::{Method, Purpose};
use crate::AuthResult;

/// Takes the messages of the account flows. A code is sent from memory after the commit.
/// A notice is saved with the change it reports. They have different types, so a code
/// cannot be saved by mistake.
#[async_trait]
pub trait AccountMailer: Send + Sync + 'static {
    /// Send a code now. Called after commit, never in a transaction.
    ///
    /// `Ok` means the mail provider accepted it. Keep the code in memory: do not store,
    /// queue or log it. A crash is meant to lose it.
    async fn send_code(&self, code: AccountCode) -> Result<(), MailError>;

    /// Save a notice in the transaction of the change it reports, to be sent once that has
    /// committed.
    ///
    /// Only write to the database here, and do not commit. The transaction may still roll
    /// back, or be tried again with a new notice. An error undoes the change.
    ///
    /// For [`AddressTaken`](NoticeContent::AddressTaken), wait for no lock of the account's.
    /// Whoever asked is waiting for the reply, and could tell that the account exists.
    async fn save_notice(&self, conn: &mut PgConnection, notice: &AccountNotice) -> AuthResult<()>;
}

/// Why a code is not known to be on its way. It carries no text, because a
/// provider's error can quote the message, and so the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailError {
    /// It was not sent, and will not be.
    NotSent,
    /// It was handed over and nobody can say what became of it. It may arrive.
    Unknown,
}

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotSent => "the message was not sent",
            Self::Unknown => "nobody knows whether the message was sent",
        })
    }
}

impl std::error::Error for MailError {}

/// One code to send. It is hidden when printed.
#[derive(Debug)]
pub struct AccountCode {
    /// `None` when the flow does not say whether the address has an account.
    pub account: Option<Uuid>,
    /// Folded.
    pub address: String,
    pub purpose: Purpose,
    pub code: SecretCode,
    /// The code is no use after this, so do not send it later.
    pub expires_at: DateTime<Utc>,
    /// Set when someone other than the person asked for the code, so no page
    /// of theirs holds it. Put it in the link to the page that takes the code.
    pub attempt_id: Option<Uuid>,
}

/// Something to tell an account's owner. It holds no code, and never says who asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountNotice {
    /// Whose mail it is. Their export and deletion cover it.
    pub account: Uuid,
    /// Folded. Send it here and nowhere else: the account may have moved since.
    pub address: String,
    pub content: NoticeContent,
}

/// What a notice says. The product chooses the words.
///
/// It can be stored as JSON. It is not `non_exhaustive`, so a product that matches without
/// a catch-all stops compiling when a kind is added, and does not drop it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoticeContent {
    /// Someone signed in proved this address with a code. Name every method, so that
    /// a person who does not recognise one can act. There is one entry for each.
    AddressVerified { methods: Vec<Method> },
    /// This method was added to the account. If it was not them, they need to act now.
    MethodAdded { method: Method },
    /// This method was removed from the account.
    MethodRemoved { method: Method },
    /// The password was changed or reset, and every session ended. `methods` are the
    /// others still on the account, one entry for each. Name them, so that a person who
    /// does not recognise one can act.
    PasswordChanged { methods: Vec<Method> },
    /// The account has moved to another address. This goes to the one it had.
    AddressChanged,
    /// Someone asked to move their account to this address, which already has one. Nothing
    /// changed. The notice belongs to the account that has the address. Do not say who
    /// asked.
    AddressTaken,
    /// Support removed these, one entry for each, and every session ended.
    SecondFactorReset { removed: Vec<Method> },
    /// A recovery code was used in place of the authenticator. `left` still work.
    RecoveryCodeUsed { left: usize },
}

/// A code or secret in the clear. It exists only between being made and being sent or
/// shown.
pub struct SecretCode(String);

impl SecretCode {
    pub(super) fn new(code: String) -> Self {
        Self(code)
    }

    /// For the message or the page itself, and nothing else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretCode([REDACTED])")
    }
}

/// Counts codes being sent behind a reply, so shutdown can wait for them.
#[derive(Clone)]
pub(super) struct InHand(Arc<watch::Sender<usize>>);

/// One of them. It counts until it is dropped, even by a panic.
pub(super) struct Held(InHand);

impl InHand {
    pub(super) fn new() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }

    pub(super) fn hold(&self) -> Held {
        self.0.send_modify(|held| *held += 1);
        Held(self.clone())
    }

    pub(super) async fn none_left(&self) {
        // It fails only if the sender is gone, and `self` holds it.
        let _ = self.0.subscribe().wait_for(|held| *held == 0).await;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0 .0.send_modify(|held| *held -= 1);
    }
}
