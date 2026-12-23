//! The reads step 1 makes from Stripe. Nothing here can move money.

use std::fmt;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::{redirect, retry, Client, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::error::PaymentSetupError;
use crate::event::{self, EventFacts};
use crate::settings::AccountSettings;
use crate::words::Mode;

pub(crate) const ORIGIN: &str = "https://api.stripe.com";

/// Named on every request, so an account's own default cannot change a reply.
pub const STRIPE_API_VERSION: &str = "2026-12-16.endive";

/// The limit on one call, from connecting to reading the reply.
pub const STRIPE_CALL_TIME: Duration = Duration::from_secs(10);

const MAX_REPLY_BYTES: usize = 1024 * 1024;

/// What Stripe said to one question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer<T> {
    Is(T),
    /// There is no such thing for this key.
    Missing,
    /// Stripe rejects the key, or the key may not ask.
    Refused,
    /// An error, a timeout, or a reply we cannot read.
    Unclear,
}

/// The two reads that say whose key it is. Neither is enough alone: the account
/// does not say which mode it is in.
#[derive(Debug)]
pub(crate) struct KeyReading {
    pub account: Answer<String>,
    pub mode: Answer<Mode>,
}

pub(crate) struct StripeClient {
    client: Client,
    origin: String,
}

#[derive(Deserialize)]
struct Account {
    id: String,
    object: String,
}

#[derive(Deserialize)]
struct Balance {
    object: String,
    livemode: bool,
}

impl StripeClient {
    pub(crate) fn new(settings: &AccountSettings) -> Result<Self, PaymentSetupError> {
        let problem = |problem| PaymentSetupError::Settings { problem };
        let mut key = HeaderValue::from_str(&format!("Bearer {}", settings.api_key))
            .map_err(|_| problem("an API key has characters a key cannot have"))?;
        key.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, key);
        headers.insert(
            "stripe-version",
            HeaderValue::from_static(STRIPE_API_VERSION),
        );
        let client = Client::builder()
            .default_headers(headers)
            .timeout(settings.call_time)
            // A redirect would forward the key to another host.
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .build()
            .map_err(|_| problem("could not build the HTTP client"))?;
        Ok(Self {
            client,
            origin: settings.origin.clone(),
        })
    }

    pub(crate) async fn read_key(&self) -> KeyReading {
        let (account, balance) = tokio::join!(
            self.get::<Account>("/v1/account"),
            self.get::<Balance>("/v1/balance"),
        );
        KeyReading {
            account: account.keep(|account| {
                (account.object == "account" && event::is_plain_id(&account.id))
                    .then_some(account.id)
            }),
            mode: balance.keep(|balance| {
                (balance.object == "balance").then_some(if balance.livemode {
                    Mode::Live
                } else {
                    Mode::Test
                })
            }),
        }
    }

    /// `id` must have passed [`event::is_plain_id`].
    pub(crate) async fn event(&self, id: &str) -> Answer<EventFacts> {
        self.get_bytes(&format!("/v1/events/{id}"))
            .await
            .keep(|body| event::read(&body).ok())
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Answer<T> {
        self.get_bytes(path)
            .await
            .keep(|body| serde_json::from_slice(&body).ok())
    }

    async fn get_bytes(&self, path: &str) -> Answer<Vec<u8>> {
        let url = format!("{}{path}", self.origin);
        let Ok(mut response) = self.client.get(url).send().await else {
            return Answer::Unclear;
        };
        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Answer::Missing,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Answer::Refused,
            _ => return Answer::Unclear,
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_REPLY_BYTES => {
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => return Answer::Is(body),
                Ok(Some(_)) | Err(_) => return Answer::Unclear,
            }
        }
    }
}

impl<T> Answer<T> {
    /// Read the answer. One that cannot be read is no clear answer.
    fn keep<U>(self, read: impl FnOnce(T) -> Option<U>) -> Answer<U> {
        match self {
            Self::Is(value) => read(value).map_or(Answer::Unclear, Answer::Is),
            Self::Missing => Answer::Missing,
            Self::Refused => Answer::Refused,
            Self::Unclear => Answer::Unclear,
        }
    }
}

impl fmt::Debug for StripeClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StripeClient")
            .field("api_key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}
