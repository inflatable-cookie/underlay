//! Handing a message to the product's sender.

use std::{fmt, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::watch;
use underlay_core::Uuid;

use super::types::{Method, Purpose};

/// Renders and sends one message. Called after commit, never in a transaction.
#[async_trait]
pub trait AccountMailer: Send + Sync + 'static {
    /// `Ok` means the mail provider accepted it.
    ///
    /// Keep the message in memory: do not store, queue or log it. It can hold
    /// a code, and a crash is meant to lose it.
    async fn send(&self, message: AccountMessage) -> Result<(), MailError>;
}

/// Why a message is not known to be on its way. It carries no text, because a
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

/// One message to send. The code in it is hidden when printed.
#[derive(Debug)]
pub struct AccountMessage {
    /// `None` when the flow does not say whether the address has an account.
    pub account: Option<Uuid>,
    /// Folded.
    pub address: String,
    pub content: MessageContent,
}

/// What a message says. The product chooses the words.
///
/// Every kind is here to be handled. It is not `non_exhaustive`, so a mailer that
/// matches without a catch-all stops compiling when a kind is added, and does not
/// drop it.
#[derive(Debug)]
pub enum MessageContent {
    Code {
        purpose: Purpose,
        code: SecretCode,
        /// The code is no use after this, so do not send it later.
        expires_at: DateTime<Utc>,
        /// Set when someone other than the person asked for the code, so no page
        /// of theirs holds it. Put it in the link to the page that takes the code.
        attempt_id: Option<Uuid>,
    },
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
    /// changed. Do not say who asked.
    AddressTaken,
    /// Support removed these, one entry for each, and every session ended.
    SecondFactorReset { removed: Vec<Method> },
    /// A recovery code was used in place of the authenticator. `left` still work.
    RecoveryCodeUsed { left: usize },
}

impl MessageContent {
    /// For logs.
    pub(super) fn kind(&self) -> &str {
        match self {
            Self::Code { purpose, .. } => purpose.as_str(),
            Self::AddressVerified { .. } => "address_verified",
            Self::MethodAdded { .. } => "method_added",
            Self::MethodRemoved { .. } => "method_removed",
            Self::PasswordChanged { .. } => "password_changed",
            Self::AddressChanged => "address_changed",
            Self::AddressTaken => "address_taken",
            Self::SecondFactorReset { .. } => "second_factor_reset",
            Self::RecoveryCodeUsed { .. } => "recovery_code_used",
        }
    }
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

/// Counts messages being sent behind a reply, so shutdown can wait for them.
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
