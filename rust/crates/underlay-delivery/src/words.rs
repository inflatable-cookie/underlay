//! The words stored in `delivery` tables.
//!
//! A newer build may have stored a word this one does not know, so every
//! `parse` returns `None` for it and the caller decides. Unknown means stop.

use std::fmt;

macro_rules! stored_words {
    ($($(#[$doc:meta])* $name:ident { $($(#[$variant_doc:meta])* $variant:ident => $word:literal,)+ })+) => {
        $(
            $(#[$doc])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
            pub enum $name {
                $($(#[$variant_doc])* $variant,)+
            }

            impl $name {
                /// Every known value.
                pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

                /// The stored word.
                pub const fn as_str(self) -> &'static str {
                    match self {
                        $(Self::$variant => $word,)+
                    }
                }

                /// Read a stored word. `None` means this build does not know it.
                pub fn parse(word: &str) -> Option<Self> {
                    match word {
                        $($word => Some(Self::$variant),)+
                        _ => None,
                    }
                }
            }

            impl fmt::Display for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str(self.as_str())
                }
            }
        )+
    };
}

stored_words! {
    /// What a secret is for. A leak of one says nothing about the others.
    KeyUse {
        Address => "address",
        Dedupe => "dedupe",
        Event => "event",
    }

    /// How a message reaches someone.
    Channel {
        Email => "email",
        InApp => "in_app",
    }

    /// When an optional purpose may be sent.
    PurposeRule {
        NeedsConsent => "needs_consent",
        AllowedUntilStopped => "allowed_until_stopped",
    }

    /// Where a message has got to.
    MessageStatus {
        Queued => "queued",
        Sending => "sending",
        Sent => "sent",
        /// We cannot tell whether the provider took it. It is not sent again.
        Unknown => "unknown",
        Delivered => "delivered",
        Bounced => "bounced",
        Complained => "complained",
        Failed => "failed",
        Skipped => "skipped",
        Cancelled => "cancelled",
        Expired => "expired",
        /// Waiting for the new queue during a product's move.
        Takeover => "takeover",
        /// Being sent by the product's old code during its move.
        OldSender => "old_sender",
    }

    /// How a finished attempt ended. The words match
    /// [`DeliveryOutcome::as_str`](underlay_email::DeliveryOutcome::as_str).
    AttemptOutcome {
        Accepted => "accepted",
        Refused => "refused",
        TryLater => "try_later",
        NotReady => "not_ready",
        Unknown => "unknown",
    }

    /// What a provider told us later.
    EventKind {
        Delivered => "delivered",
        HardBounce => "hard_bounce",
        SoftBounce => "soft_bounce",
        Complaint => "complaint",
        Unsubscribed => "unsubscribed",
        ProviderBlocked => "provider_blocked",
    }

    /// Why an address is stopped. A live stop with an unknown reason stops
    /// every optional message.
    SuppressionReason {
        HardBounce => "hard_bounce",
        Complaint => "complaint",
        OperatorBlock => "operator_block",
        Unsubscribed => "unsubscribed",
    }

    /// Where a stop came from.
    SuppressionSource {
        Event => "event",
        Link => "link",
        Preferences => "preferences",
        Staff => "staff",
        Erasure => "erasure",
        Import => "import",
        Restore => "restore",
    }

    /// An answer about consent.
    Decision {
        Granted => "granted",
        Withdrawn => "withdrawn",
    }

    /// The state of a throttle claim.
    ThrottleState {
        Reserved => "reserved",
        Used => "used",
        Released => "released",
    }

    /// The kind of record an erasure clears.
    ErasureKind {
        Messages => "messages",
        InApp => "in_app",
        Stops => "stops",
        Consent => "consent",
        Tokens => "tokens",
        Throttles => "throttles",
    }
}

/// What a stop covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuppressionScope {
    /// Everything, codes included.
    All,
    /// Every optional message.
    Optional,
    /// One purpose, by its key.
    Purpose(String),
}

impl SuppressionScope {
    /// Read a stored scope. `None` means this build does not know it, and a
    /// live stop with an unknown scope stops everything.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "all" => Some(Self::All),
            "optional" => Some(Self::Optional),
            _ => word
                .strip_prefix("purpose:")
                .filter(|key| !key.is_empty())
                .map(|key| Self::Purpose(key.to_owned())),
        }
    }
}

impl fmt::Display for SuppressionScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Optional => f.write_str("optional"),
            Self::Purpose(key) => write!(f, "purpose:{key}"),
        }
    }
}
