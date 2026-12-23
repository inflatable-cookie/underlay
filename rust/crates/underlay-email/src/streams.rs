//! The service and optional mail streams, and the check that stops a test
//! system mailing real people or a live one sending codes nowhere.
//!
//! See [the mail account guard](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#mail-account-guard).

use std::fmt;
use std::future::Future;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use thiserror::Error;
use uuid::Uuid;

use crate::adapter::EmailAdapter;
use crate::deliver::{
    plain_sender, AdapterSupport, DeliveryOutcome, MailAccount, MessageKind, MessageLookup,
    OutcomeReason, OutgoingEmail, StreamCheck, PROVIDER_CALL_TIME,
};
use crate::events::ProviderStops;
use crate::types::EmailAddress;

/// What the product says a provider's account must be. There is no default.
///
/// Use [`MustBeTest`](Self::MustBeTest) everywhere outside production, except
/// for a local mail catcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountCheck {
    MustBeTest,
    MustBeLive,
    NotChecked,
}

impl AccountCheck {
    /// The setting's value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MustBeTest => "must_be_test",
            Self::MustBeLive => "must_be_live",
            Self::NotChecked => "not_checked",
        }
    }
}

impl FromStr for AccountCheck {
    type Err = UnknownAccountCheck;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [Self::MustBeTest, Self::MustBeLive, Self::NotChecked]
            .into_iter()
            .find(|check| check.as_str() == value)
            .ok_or(UnknownAccountCheck)
    }
}

/// The setting holds none of the three values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the mail account check must be must_be_test, must_be_live or not_checked")]
pub struct UnknownAccountCheck;

/// One adapter, the sender it uses and what its account must be.
#[derive(Clone)]
pub struct MailStream {
    adapter: Arc<dyn EmailAdapter>,
    from: EmailAddress,
    account: AccountCheck,
}

impl MailStream {
    /// Describe a stream. Nothing is checked until [`MailStreams::start`].
    pub fn new(adapter: Arc<dyn EmailAdapter>, from: EmailAddress, account: AccountCheck) -> Self {
        Self {
            adapter,
            from,
            account,
        }
    }

    fn name(&self, kind: MessageKind) -> String {
        self.adapter.stream().unwrap_or(kind.as_str()).to_owned()
    }
}

impl fmt::Debug for MailStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailStream")
            .field("provider", &self.adapter.name())
            .field("stream", &self.adapter.stream())
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

/// Checked streams. The only way to get one is [`start`](Self::start), so
/// credentials are always checked before their first use. Call it again before
/// using changed ones.
#[derive(Debug, Clone)]
pub struct MailStreams {
    service: MailStream,
    optional: Option<MailStream>,
}

/// Streams that may be used, and what staff should look at.
#[derive(Debug)]
#[must_use = "raise the alerts before using the streams"]
pub struct StartedMail {
    pub streams: MailStreams,
    pub alerts: Vec<MailAlert>,
}

impl MailStreams {
    /// Check both streams and their accounts. Call before any worker starts.
    ///
    /// Pass no optional stream only if the product sends no optional mail. An
    /// optional message then goes nowhere. It never falls back to the service
    /// stream.
    ///
    /// # Errors
    ///
    /// Names the provider and stream that is wrong, never a credential.
    pub async fn start(
        service: MailStream,
        optional: Option<MailStream>,
    ) -> Result<StartedMail, MailSetupError> {
        for (kind, stream) in [
            (MessageKind::Service, Some(&service)),
            (MessageKind::Optional, optional.as_ref()),
        ] {
            if stream.is_some_and(|stream| plain_sender(&stream.from).is_err()) {
                return Err(MailSetupError::Sender { kind });
            }
        }
        if let Some(optional) = &optional {
            keep_apart(&service, optional)?;
        }

        let mut alerts = Vec::new();
        check(MessageKind::Service, &service, &mut alerts).await?;
        if let Some(optional) = &optional {
            check(MessageKind::Optional, optional, &mut alerts).await?;
        }
        Ok(StartedMail {
            streams: Self { service, optional },
            alerts,
        })
    }

    // Private: a caller holding the adapter could send optional mail on the
    // service stream.
    fn get(&self, kind: MessageKind) -> Option<&MailStream> {
        match kind {
            MessageKind::Service => Some(&self.service),
            MessageKind::Optional => self.optional.as_ref(),
        }
    }

    /// The provider and stream names a message of this kind is recorded under.
    pub fn names(&self, kind: MessageKind) -> Option<(&'static str, String)> {
        self.get(kind)
            .map(|stream| (stream.adapter.name(), stream.name(kind)))
    }

    /// What the provider for this kind of message can do.
    pub fn supports(&self, kind: MessageKind) -> Option<AdapterSupport> {
        self.get(kind).map(|stream| stream.adapter.supports())
    }

    /// Ask the provider for this kind of message whether it has one of ours.
    pub async fn lookup(&self, kind: MessageKind, message_id: Uuid) -> MessageLookup {
        match self.get(kind) {
            Some(stream) => stream.adapter.lookup(message_id).await,
            None => MessageLookup::Unavailable,
        }
    }

    /// Ask each stream's provider for the addresses it has stopped since `since`.
    ///
    /// For recovering stops after a restore. One entry for each stream, with the
    /// name it is recorded under.
    pub async fn stops_since(
        &self,
        since: DateTime<Utc>,
    ) -> Vec<(&'static str, String, ProviderStops)> {
        let mut answers = Vec::new();
        for kind in [MessageKind::Service, MessageKind::Optional] {
            if let Some(stream) = self.get(kind) {
                let stops = stream.adapter.stops_since(since).await;
                answers.push((stream.adapter.name(), stream.name(kind), stops));
            }
        }
        answers
    }

    /// Make one call for one message, on the stream for its kind.
    pub async fn deliver(&self, message: &OutgoingEmail) -> DeliveryOutcome {
        match self.get(message.kind()) {
            Some(stream) => stream.adapter.deliver(&stream.from, message).await,
            None => DeliveryOutcome::not_ready(OutcomeReason::NotSupported),
        }
    }
}

fn keep_apart(service: &MailStream, optional: &MailStream) -> Result<(), MailSetupError> {
    let provider = service.adapter.name();
    if provider != optional.adapter.name() {
        return Ok(());
    }
    if service.account != optional.account {
        return Err(MailSetupError::ChecksDiffer { provider });
    }
    let stream = service.name(MessageKind::Service);
    if stream == optional.name(MessageKind::Optional) {
        return Err(MailSetupError::SharedStream { provider, stream });
    }
    // Without a stream on each side, only the sender tells the two apart.
    let named = service.adapter.stream().is_some() && optional.adapter.stream().is_some();
    // Compare what is sent, not what was typed.
    let sent_as = |stream: &MailStream| {
        plain_sender(&stream.from).map(|from| from.email.to_ascii_lowercase())
    };
    if !named && sent_as(service).ok() == sent_as(optional).ok() {
        return Err(MailSetupError::SharedSender { provider });
    }
    Ok(())
}

async fn check(
    kind: MessageKind,
    stream: &MailStream,
    alerts: &mut Vec<MailAlert>,
) -> Result<(), MailSetupError> {
    let provider = stream.adapter.name();
    let name = stream.name(kind);

    if stream.account != AccountCheck::NotChecked {
        let account = in_time(stream.adapter.account())
            .await
            .unwrap_or(MailAccount::Unknown);
        match (stream.account, account) {
            (AccountCheck::MustBeTest, MailAccount::Live) => {
                return Err(MailSetupError::AccountLive {
                    provider,
                    stream: name,
                });
            }
            (AccountCheck::MustBeTest, MailAccount::Unknown) => {
                return Err(MailSetupError::AccountUnchecked {
                    provider,
                    stream: name,
                });
            }
            (AccountCheck::MustBeLive, MailAccount::Test) => {
                return Err(MailSetupError::AccountTest {
                    provider,
                    stream: name,
                });
            }
            // A provider that cannot answer must not stop codes.
            (AccountCheck::MustBeLive, MailAccount::Unknown) => alerts.push(MailAlert {
                provider,
                stream: name.clone(),
                problem: MailProblem::AccountUnchecked,
            }),
            _ => {}
        }
    }

    match in_time(stream.adapter.check_stream(kind))
        .await
        .unwrap_or(StreamCheck::Unread)
    {
        StreamCheck::Ready => {}
        StreamCheck::Wrong(problem) => {
            return Err(MailSetupError::Stream {
                provider,
                stream: name,
                problem,
            });
        }
        StreamCheck::Unread => alerts.push(MailAlert {
            provider,
            stream: name,
            problem: MailProblem::StreamUnchecked,
        }),
    }
    Ok(())
}

async fn in_time<T>(check: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(PROVIDER_CALL_TIME, check).await.ok()
}

/// Something staff should look at, though sending may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailAlert {
    pub provider: &'static str,
    pub stream: String,
    pub problem: MailProblem,
}

/// What a [`MailAlert`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MailProblem {
    /// The account must be live, and the provider could not confirm it.
    AccountUnchecked,
    /// The stream's settings could not be read at the provider.
    StreamUnchecked,
}

impl fmt::Display for MailAlert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            provider, stream, ..
        } = self;
        match self.problem {
            MailProblem::AccountUnchecked => write!(
                f,
                "{provider} did not confirm that the account for stream {stream:?} is live"
            ),
            MailProblem::StreamUnchecked => {
                write!(f, "{provider} settings for stream {stream:?} were not read")
            }
        }
    }
}

/// Why mail may not start.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum MailSetupError {
    #[error(
        "mail_account_test: the {provider} account for stream {stream:?} is a test account, \
         and the setting is must_be_live"
    )]
    AccountTest {
        provider: &'static str,
        stream: String,
    },
    #[error(
        "mail_account_live: the {provider} account for stream {stream:?} is a live account, \
         and the setting is must_be_test"
    )]
    AccountLive {
        provider: &'static str,
        stream: String,
    },
    #[error(
        "mail_account_unchecked: {provider} did not confirm that the account for stream \
         {stream:?} is a test account, and the setting is must_be_test"
    )]
    AccountUnchecked {
        provider: &'static str,
        stream: String,
    },
    #[error("mail_stream_wrong: {provider} stream {stream:?}: {problem}")]
    Stream {
        provider: &'static str,
        stream: String,
        problem: &'static str,
    },
    #[error("mail_stream_shared: service and optional mail both use {provider} stream {stream:?}")]
    SharedStream {
        provider: &'static str,
        stream: String,
    },
    #[error(
        "mail_sender_shared: service and optional mail use {provider} without a stream each, \
         so they need different sender addresses"
    )]
    SharedSender { provider: &'static str },
    #[error("mail_checks_differ: {provider} has two different mail account check settings")]
    ChecksDiffer { provider: &'static str },
    #[error("mail_sender_invalid: the sender for {kind} mail is not a valid address")]
    Sender { kind: MessageKind },
}

impl MailSetupError {
    /// A fixed code for the problem.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::AccountTest { .. } => "mail_account_test",
            Self::AccountLive { .. } => "mail_account_live",
            Self::AccountUnchecked { .. } => "mail_account_unchecked",
            Self::Stream { .. } => "mail_stream_wrong",
            Self::SharedStream { .. } => "mail_stream_shared",
            Self::SharedSender { .. } => "mail_sender_shared",
            Self::ChecksDiffer { .. } => "mail_checks_differ",
            Self::Sender { .. } => "mail_sender_invalid",
        }
    }
}

#[cfg(test)]
#[path = "tests/streams_tests.rs"]
mod tests;
