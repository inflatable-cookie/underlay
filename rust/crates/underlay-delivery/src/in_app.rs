//! Messages that are shown in the app and sent nowhere.
//!
//! See [contract 061](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/061-message-delivery-and-consent.md#campaigns-automations-and-in-app-messages).

use std::fmt;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::delivery::{Delivery, Recipient};
use crate::error::DeliveryResult;
use crate::locks::{enter, lock_people, Isolation};
use crate::product::Template;
use crate::queue::{Queued, Sent};
use crate::words::Channel;

/// The most messages one list holds.
const LISTED: i64 = 100;

/// A message to show someone in the app. Whether they can turn it off depends on its
/// purpose, which must allow [`Channel::InApp`].
#[derive(Clone)]
pub struct InAppMessage {
    key: String,
    sent: Sent,
    template: Template,
}

impl InAppMessage {
    /// `key` and `happened_at` are as for [`ServiceMessage`](crate::ServiceMessage::new).
    /// An email about the same event needs a key of its own.
    pub fn new(
        key: impl Into<String>,
        purpose: impl Into<String>,
        person: Uuid,
        happened_at: DateTime<Utc>,
        template: Template,
    ) -> Self {
        Self {
            key: key.into(),
            sent: Sent::new(purpose, Recipient::person(person, None), happened_at),
            template,
        }
    }

    /// When it is no longer worth showing for the first time. Without this it is as for an
    /// email of the same kind. One that is already shown stays.
    pub fn until(mut self, expires_at: DateTime<Utc>) -> Self {
        self.sent.expires_at = Some(expires_at);
        self
    }

    /// The product's own ID for what this is sent for, such as a campaign or an automation.
    /// It is stored as `delivery.message.source_id`, which is indexed. It stays when a
    /// person is deleted, so never put anything about a person in it.
    pub fn from_source(mut self, source: impl Into<String>) -> Self {
        self.sent.source_id = Some(source.into());
        self
    }
}

impl fmt::Debug for InAppMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InAppMessage")
            .field("purpose", &self.sent.purpose)
            .field("template", &self.template)
            .finish_non_exhaustive()
    }
}

/// A message the person can see. The product renders it each time.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ShownInApp {
    pub id: Uuid,
    pub purpose: String,
    pub template: Template,
    pub shown_at: DateTime<Utc>,
    pub read_at: Option<DateTime<Utc>>,
}

impl Delivery {
    /// Queue a message to show in the app, once for each key. It commits or rolls back with
    /// the caller's own change, and is checked again just before it is shown.
    ///
    /// # Errors
    ///
    /// As [`queue`](Self::queue).
    pub async fn queue_in_app(
        &self,
        conn: &mut PgConnection,
        message: &InAppMessage,
    ) -> DeliveryResult<Queued> {
        let (key, sent, template) = (&message.key, &message.sent, &message.template);
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = self
            .queue_in(conn, key, sent, template, Channel::InApp, None)
            .await;
        entered.leave(conn, result).await
    }

    /// This person's newest messages in the app, newest first and at most 100. Pass the ID
    /// of whoever is signed in, never one from the request.
    pub async fn in_app(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
    ) -> DeliveryResult<Vec<ShownInApp>> {
        type Row = (
            Uuid,
            String,
            String,
            String,
            Value,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, purpose, template_key, template_version, inputs, status_at, read_at
             FROM delivery.message
             WHERE person_id = $1 AND channel = 'in_app' AND status = 'sent'
                 AND erasure_id IS NULL
             ORDER BY status_at DESC, id DESC LIMIT $2",
        )
        .bind(person)
        .bind(LISTED)
        .fetch_all(conn)
        .await?;
        let shown =
            rows.into_iter()
                .map(
                    |(id, purpose, key, version, inputs, shown_at, read_at)| ShownInApp {
                        id,
                        purpose,
                        template: Template::new(key, version, inputs),
                        shown_at,
                        read_at,
                    },
                );
        Ok(shown.collect())
    }

    /// Mark one of this person's messages as read. The first time counts, and again changes
    /// nothing. `false` if they have no such message: answer that as you would an unknown ID.
    pub async fn mark_read(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
        message: Uuid,
    ) -> DeliveryResult<bool> {
        let entered = enter(conn, Isolation::ReadCommitted).await?;
        let result = async {
            self.live_keys(conn).await?;
            lock_people(conn, [person]).await?;
            let marked = sqlx::query(
                "UPDATE delivery.message SET read_at = coalesce(read_at, clock_timestamp())
                 WHERE id = $1 AND person_id = $2 AND channel = 'in_app' AND status = 'sent'
                     AND erasure_id IS NULL",
            )
            .bind(message)
            .bind(person)
            .execute(&mut *conn)
            .await?;
            Ok(marked.rows_affected() == 1)
        }
        .await;
        entered.leave(conn, result).await
    }
}
