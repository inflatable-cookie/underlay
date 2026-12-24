//! Asking Stripe. Every call is a read: nothing here can move money.

use std::fmt;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::{redirect, retry, Client, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::error::{PaymentError, PaymentResult, PaymentSetupError};
use crate::event::{self, EventFacts};
use crate::settings::AccountSettings;
use crate::words::Mode;

pub(crate) const ORIGIN: &str = "https://api.stripe.com";

/// Named on every request, so an account's own default cannot change a reply.
/// The current one is on <https://docs.stripe.com/api/versioning>.
pub const STRIPE_API_VERSION: &str = "2026-12-16.endive";

/// The limit on one call, from connecting to reading the reply.
pub const STRIPE_CALL_TIME: Duration = Duration::from_secs(10);

/// Room for a page of [`PAGE`] large objects.
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;

/// The most Stripe puts in one page of a list.
const PAGE: usize = 100;
/// A page of whole events can be too large to read, so then ask for fewer.
const SMALL_PAGE: usize = 10;

/// What Stripe said to one question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer<T> {
    Is(T),
    /// There is no such thing for this key.
    Missing,
    /// Stripe rejects the key, or the key may not ask.
    Refused,
    /// An error or a timeout.
    Unclear,
    /// Stripe says our question is wrong, or its reply is not in a shape we know.
    /// Asking again may never help.
    Unreadable,
}

/// The two reads that say whose key it is. Neither is enough alone: the account
/// does not say which mode it is in.
#[derive(Debug)]
pub(crate) struct KeyReading {
    pub account: Answer<String>,
    pub mode: Answer<Mode>,
}

/// One page of a list, newest first.
#[derive(Deserialize)]
pub(crate) struct Page<T> {
    pub data: Vec<T>,
    pub has_more: bool,
}

impl<T: Listed> Page<T> {
    /// Where the next page starts, if there is one.
    pub(crate) fn next(&self) -> Option<String> {
        let last = self.data.last().filter(|_| self.has_more);
        last.map(|last| last.id().to_owned())
    }
}

pub(crate) trait Listed: DeserializeOwned {
    fn id(&self) -> &str;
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

    /// Every page of a list. A list that stops half-way is no answer.
    pub(crate) async fn list<T: Listed>(&self, path: &str, filter: &str) -> PaymentResult<Vec<T>> {
        let mut all: Vec<T> = Vec::new();
        loop {
            let after = all.last().map(Listed::id);
            let page = self.page(path, filter, after, PAGE).await?;
            all.extend(page.data);
            if !page.has_more {
                return Ok(all);
            }
        }
    }

    /// The page of a list after the object with this ID.
    pub(crate) async fn one_page<T: Listed>(
        &self,
        path: &str,
        filter: &str,
        after: Option<&str>,
    ) -> PaymentResult<Page<T>> {
        match self.page(path, filter, after, PAGE).await {
            Err(PaymentError::StripeUnreadable) => self.page(path, filter, after, SMALL_PAGE).await,
            page => page,
        }
    }

    async fn page<T: Listed>(
        &self,
        path: &str,
        filter: &str,
        after: Option<&str>,
        limit: usize,
    ) -> PaymentResult<Page<T>> {
        let after = after.map_or_else(String::new, |id| format!("&starting_after={id}"));
        let page: Page<T> = self
            .get(&format!("{path}?limit={limit}&{filter}{after}"))
            .await
            .found()?;
        if page.has_more && page.data.is_empty() {
            return Err(PaymentError::StripeUnreadable);
        }
        Ok(page)
    }

    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> Answer<T> {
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
            StatusCode::BAD_REQUEST => return Answer::Unreadable,
            _ => return Answer::Unclear,
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_REPLY_BYTES => {
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => return Answer::Is(body),
                Ok(Some(_)) => return Answer::Unreadable,
                Err(_) => return Answer::Unclear,
            }
        }
    }
}

impl<T> Answer<T> {
    pub(crate) fn found(self) -> PaymentResult<T> {
        match self {
            Self::Is(value) => Ok(value),
            Self::Missing => Err(PaymentError::ObjectNotOurs),
            Self::Refused => Err(PaymentError::KeyRefused),
            Self::Unclear => Err(PaymentError::StripeUnclear),
            Self::Unreadable => Err(PaymentError::StripeUnreadable),
        }
    }

    fn keep<U>(self, read: impl FnOnce(T) -> Option<U>) -> Answer<U> {
        match self {
            Self::Is(value) => read(value).map_or(Answer::Unreadable, Answer::Is),
            Self::Missing => Answer::Missing,
            Self::Refused => Answer::Refused,
            Self::Unclear => Answer::Unclear,
            Self::Unreadable => Answer::Unreadable,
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
