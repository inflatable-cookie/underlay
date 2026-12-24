//! The checks before any worker runs or request is served.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::json;
use sqlx::{PgConnection, PgPool};
use underlay_db::audit::{append_audit_log_to_table, AuditAction, AuditEntry, AuditTable};
use uuid::Uuid;

use crate::alerts::{AlertSink, PaymentAlert, PaymentProblem};
use crate::error::{PaymentError, PaymentResult, PaymentSetupError};
use crate::rows;
use crate::settings::{AccountName, AccountSettings, PaymentSettings};
use crate::staff::Actor;
use crate::stripe::{Answer, KeyReading, StripeClient};
use crate::words::Mode;
use crate::{catch_up, Inner, LiveAccount, Payments};

pub(crate) const BEGIN: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// An account made after a restore looks back this far, because an older row
/// may be lost. Stripe keeps events for 30 days.
const LOOK_BACK_DAYS: i32 = 29;

/// The parts of a stored account that start-up compares.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Stored {
    id: Uuid,
    provider_account_id: String,
    mode: String,
    api_key_fingerprint: Vec<u8>,
    proved_secrets: Vec<Vec<u8>>,
    retired: bool,
}

/// What the reads prove about an account.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Confirmed {
        provider_account_id: String,
        mode: Mode,
    },
    /// No clear answer, but this is the key Stripe last confirmed.
    LastConfirmed {
        provider_account_id: String,
        mode: Mode,
    },
}

/// Both [start-up tables](https://github.com/inflatable-cookie/underlay/blob/main/docs/knowledge/contracts/062-payment-event-intake.md#start-up)
/// for one account. A failure wins over anything unclear.
fn judge(
    settings: &AccountSettings,
    fingerprint: &[u8; 32],
    reading: &KeyReading,
    stored: Option<&Stored>,
) -> Result<Verdict, PaymentSetupError> {
    let account = || settings.name.clone();
    let unchecked = || PaymentSetupError::AccountUnchecked { account: account() };
    let stored = stored
        .map(|row| {
            Mode::parse(&row.mode)
                .map(|mode| (row, mode))
                .ok_or_else(unchecked)
        })
        .transpose()?;

    if let Some((row, mode)) = stored {
        let other_account =
            matches!(&reading.account, Answer::Is(id) if *id != row.provider_account_id);
        let other_mode = matches!(reading.mode, Answer::Is(read) if read != mode);
        if other_account || other_mode {
            return Err(PaymentSetupError::WrongAccount { account: account() });
        }
    }
    // What is stored is known, even when Stripe is down.
    let mode = match reading.mode {
        Answer::Is(mode) => Some(mode),
        _ => stored.map(|(_, mode)| mode),
    };
    match mode {
        Some(mode) if settings.must_be.allows(mode) => {}
        Some(Mode::Test) => return Err(PaymentSetupError::AccountTest { account: account() }),
        Some(Mode::Live) => return Err(PaymentSetupError::AccountLive { account: account() }),
        None => return Err(unchecked()),
    }
    if matches!(reading.account, Answer::Refused) || matches!(reading.mode, Answer::Refused) {
        return Err(unchecked());
    }
    if let (Answer::Is(id), Answer::Is(mode)) = (&reading.account, &reading.mode) {
        return Ok(Verdict::Confirmed {
            provider_account_id: id.clone(),
            mode: *mode,
        });
    }
    match stored {
        Some((row, Mode::Live)) if row.api_key_fingerprint == fingerprint => {
            Ok(Verdict::LastConfirmed {
                provider_account_id: row.provider_account_id.clone(),
                mode: Mode::Live,
            })
        }
        _ => Err(unchecked()),
    }
}

impl Payments {
    /// Check the schema, then every account with Stripe and the database.
    ///
    /// Nothing is stored unless every account passes. Call it again before
    /// using a changed credential, and keep the old [`Payments`] until it
    /// succeeds. Alerts are raised before this returns.
    ///
    /// # Errors
    ///
    /// Names the account and what is wrong, never a credential.
    pub async fn start(
        pool: PgPool,
        settings: PaymentSettings,
        alerts: Arc<dyn AlertSink>,
    ) -> Result<Self, PaymentSetupError> {
        settings.check()?;
        let mut conn = pool.acquire().await?;
        crate::schema::check_schema(&mut conn).await?;
        drop(conn);

        let mut accounts = settings.accounts.clone();
        // Two processes starting together lock the rows in the same order.
        accounts.sort_by(|a, b| a.name.cmp(&b.name));
        let mut checks = Vec::new();
        for account in accounts {
            let stripe = StripeClient::new(&account)?;
            // No lock is held and no transaction is open during these calls.
            let reading = stripe.read_key().await;
            checks.push((account, stripe, reading));
        }

        let mut problems = Vec::new();
        let mut live = HashMap::new();
        let mut tx = pool.begin_with(BEGIN).await?;
        sqlx::query("SET LOCAL lock_timeout = '5s'")
            .execute(&mut *tx)
            .await?;
        let started = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *tx)
            .await?;
        refuse_missing(&mut tx, &checks).await?;
        for (account, stripe, reading) in checks {
            let (row, found) = store(&mut tx, &settings, &account, &reading).await?;
            problems.extend(found.into_iter().map(|problem| PaymentAlert {
                account: account.name.clone(),
                problem,
            }));
            live.insert(
                account.name,
                LiveAccount {
                    id: row.id,
                    provider_account_id: row.provider_account_id,
                    mode: row.mode,
                    secrets: account.signing_secrets,
                    stripe,
                    confirmed: row.confirmed.into(),
                    watch: Default::default(),
                },
            );
        }
        tx.commit().await?;

        for problem in problems {
            alerts.raise(problem);
        }
        let payments = Self {
            inner: Arc::new(Inner {
                pool,
                accounts: live,
                product: settings.product,
                restore_number: settings.restore_number,
                audit: settings.audit,
                delete_guard: settings.delete_guard,
                keep: settings.keep,
                alerts,
                started,
            }),
        };
        Ok(payments)
    }

    /// Ask again whose key it is, if Stripe did not say at start-up. Nothing is
    /// applied before it does.
    pub(crate) async fn confirm(&self, live: &LiveAccount) -> PaymentResult<()> {
        if live.confirmed.load(Ordering::Acquire) {
            return Ok(());
        }
        let reading = live.stripe.read_key().await;
        let (account, mode) = (reading.account.found()?, reading.mode.found()?);
        if account != live.provider_account_id || mode != live.mode {
            return Err(PaymentError::AccountUnchecked);
        }
        sqlx::query(
            "UPDATE payment.account SET checked_at = now(), updated_at = now() WHERE id = $1",
        )
        .bind(live.id)
        .execute(&self.inner.pool)
        .await?;
        live.confirmed.store(true, Ordering::Release);
        Ok(())
    }
}

async fn refuse_missing(
    conn: &mut PgConnection,
    checks: &[(AccountSettings, StripeClient, KeyReading)],
) -> Result<(), PaymentSetupError> {
    let names: Vec<&str> = checks
        .iter()
        .map(|(account, ..)| account.name.as_str())
        .collect();
    let missing: Option<String> = sqlx::query_scalar(
        "SELECT name FROM payment.account
         WHERE retired_at IS NULL AND name <> ALL($1) ORDER BY name LIMIT 1",
    )
    .bind(names)
    .fetch_optional(conn)
    .await?;
    match missing {
        Some(account) => Err(PaymentSetupError::AccountMissing { account }),
        None => Ok(()),
    }
}

struct Checked {
    id: Uuid,
    provider_account_id: String,
    mode: Mode,
    confirmed: bool,
}

async fn lock(conn: &mut PgConnection, name: &AccountName) -> Result<Option<Stored>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, provider_account_id, mode, api_key_fingerprint, proved_secrets,
                retired_at IS NOT NULL AS retired
         FROM payment.account WHERE name = $1 FOR NO KEY UPDATE",
    )
    .bind(name.as_str())
    .fetch_optional(conn)
    .await
}

/// Judge one account against its locked row, and write down what was proved.
async fn store(
    conn: &mut PgConnection,
    settings: &PaymentSettings,
    account: &AccountSettings,
    reading: &KeyReading,
) -> Result<(Checked, Vec<PaymentProblem>), PaymentSetupError> {
    let fingerprint = underlay_core::secret::fingerprint(account.api_key.as_bytes());
    let mut problems = Vec::new();
    let mut row = lock(conn, &account.name).await?;
    if row.is_none() {
        let verdict = judge(account, &fingerprint, reading, None)?;
        if let Verdict::Confirmed {
            provider_account_id,
            mode,
        } = verdict
        {
            let restored = settings.restore_number.was_raised();
            // `restore_number` stays 0. While settings say more, the account is
            // held until staff release it.
            let made = sqlx::query(
                "INSERT INTO payment.account
                     (id, name, provider_account_id, mode, api_key_fingerprint, checked_at,
                      caught_up_to)
                 VALUES ($1, $2, $3, $4, $5, now(), now() - make_interval(days => $6))
                 ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(account.name.as_str())
            .bind(provider_account_id)
            .bind(mode.as_str())
            .bind(&fingerprint[..])
            .bind(if restored { LOOK_BACK_DAYS } else { 0 })
            .execute(&mut *conn)
            .await?
            .rows_affected();
            if made == 1 && restored {
                problems.push(PaymentProblem::MadeAfterRestore);
            }
        }
        // Made just now, here or by another process starting at the same time.
        row = lock(conn, &account.name).await?;
    }
    let Some(row) = row else {
        // Only the Stripe account could have clashed.
        return Err(PaymentSetupError::AccountShared {
            account: account.name.clone(),
        });
    };

    let details = json!({ "account": account.name });
    let checked = match judge(account, &fingerprint, reading, Some(&row))? {
        Verdict::Confirmed {
            provider_account_id,
            mode,
        } => {
            sqlx::query(
                "UPDATE payment.account
                 SET api_key_fingerprint = $2, checked_at = now(), updated_at = now()
                 WHERE id = $1",
            )
            .bind(row.id)
            .bind(&fingerprint[..])
            .execute(&mut *conn)
            .await?;
            if row.api_key_fingerprint != fingerprint {
                let entry = audit_entry(ACCOUNT, row.id, None, "payments.key_changed", details);
                append_audit_log_to_table(&mut *conn, &settings.audit, entry).await?;
                problems.push(PaymentProblem::KeyChanged);
            }
            Checked {
                id: row.id,
                provider_account_id,
                mode,
                confirmed: true,
            }
        }
        Verdict::LastConfirmed {
            provider_account_id,
            mode,
        } => {
            problems.push(PaymentProblem::KeyUnconfirmed);
            Checked {
                id: row.id,
                provider_account_id,
                mode,
                confirmed: false,
            }
        }
    };
    let count = say_unproved(conn, settings, account, &row).await?;
    if count > 0 {
        problems.push(PaymentProblem::SecretsUnproved { count });
    }
    if row.retired {
        problems.push(PaymentProblem::Retired);
    } else {
        let queued = catch_up::queue_at_start(conn, row.id).await;
        queued.map_err(|error| match error {
            PaymentError::Database(error) => error.into_source(),
            _ => sqlx::Error::Protocol("a job could not be queued".into()),
        })?;
    }
    Ok((checked, problems))
}

/// Write down signing secrets that no event has proved, each once. The audit
/// table remembers them, so a restart does not say it again. Returns how many
/// are new.
async fn say_unproved(
    conn: &mut PgConnection,
    settings: &PaymentSettings,
    account: &AccountSettings,
    row: &Stored,
) -> Result<usize, PaymentSetupError> {
    const ACTION: &str = "payments.secret_unproved";
    // Of a long random secret, so it gives nothing away.
    let mut unproved: Vec<String> = (account.signing_secrets.iter())
        .map(|secret| secret.fingerprint())
        .filter(|secret| !row.proved_secrets.iter().any(|proved| proved == secret))
        .map(|secret| secret.iter().map(|byte| format!("{byte:02x}")).collect())
        .collect();
    let said: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT secret FROM {}, jsonb_array_elements_text(details->'secrets') AS secret
         WHERE action = $1 AND resource_id = $2
             AND jsonb_typeof(details->'secrets') = 'array'",
        settings.audit.quoted()
    )))
    .bind(ACTION)
    .bind(row.id)
    .fetch_all(&mut *conn)
    .await?;
    unproved.retain(|secret| !said.contains(secret));
    if !unproved.is_empty() {
        let details = json!({ "account": account.name, "secrets": unproved });
        let entry = audit_entry(ACCOUNT, row.id, None, ACTION, details);
        append_audit_log_to_table(conn, &settings.audit, entry).await?;
    }
    Ok(unproved.len())
}

pub(crate) const ACCOUNT: &str = "payment_account";

pub(crate) fn audit_entry(
    resource: &str,
    id: Uuid,
    by: Option<Uuid>,
    action: &str,
    details: serde_json::Value,
) -> AuditEntry {
    AuditEntry::new(by, AuditAction::Custom(action.to_owned()), resource, id).with_details(details)
}

/// Say on purpose that an account is no longer used, so that
/// [`Payments::start`] stops asking for it. Repeating it changes nothing.
///
/// Not a method, because start-up fails until this is done if settings have
/// already dropped the account.
///
/// # Errors
///
/// Refuses an unknown account, a blank reason, and an account with a payment
/// that Stripe may still take, or a subscription that is not over.
pub async fn retire_account(
    pool: &PgPool,
    audit: &AuditTable,
    account: &AccountName,
    by: Actor,
    reason: &str,
) -> PaymentResult<()> {
    retire(pool, audit, account, by, reason, false).await
}

/// Retire an account that Stripe has closed, though it still has payments that
/// were never finished, or subscriptions. Each is ended here. The product is not told, because
/// its hook may not be running.
///
/// Only for an account that can no longer take money. Anything it takes after
/// this is not recorded.
///
/// # Errors
///
/// Refuses an unknown account and a blank reason.
pub async fn retire_closed_account(
    pool: &PgPool,
    audit: &AuditTable,
    account: &AccountName,
    by: Actor,
    reason: &str,
) -> PaymentResult<()> {
    retire(pool, audit, account, by, reason, true).await
}

/// A change by staff says why.
pub(crate) fn check_reason(reason: &str) -> PaymentResult<()> {
    if reason.trim().is_empty() {
        return Err(PaymentError::ReasonMissing);
    }
    Ok(())
}

async fn retire(
    pool: &PgPool,
    audit: &AuditTable,
    account: &AccountName,
    by: Actor,
    reason: &str,
    is_closed: bool,
) -> PaymentResult<()> {
    check_reason(reason)?;
    let mut tx = pool.begin_with(BEGIN).await?;
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    let Some(row) = lock(&mut tx, account).await? else {
        return Err(PaymentError::AccountUnknown);
    };
    if row.retired {
        return Ok(());
    }
    let subscriptions: Vec<Uuid> = if rows::has_subscription_table(&mut tx).await? {
        let live = sqlx::query_scalar(
            "SELECT id FROM payment.subscription
             WHERE account_id = $1
                 AND status NOT IN ('canceled', 'incomplete_expired', 'never_started')
             ORDER BY id FOR NO KEY UPDATE",
        );
        live.bind(row.id).fetch_all(&mut *tx).await?
    } else {
        Vec::new()
    };
    let live: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM payment.payment
         WHERE account_id = $1 AND status NOT IN ('paid', 'ended')
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(row.id)
    .fetch_all(&mut *tx)
    .await?;
    if !(live.is_empty() && subscriptions.is_empty()) && !is_closed {
        return Err(PaymentError::AccountInUse);
    }
    sqlx::query(
        "UPDATE payment.payment SET status = 'ended', updated_at = now() WHERE id = ANY($1)",
    )
    .bind(&live)
    .execute(&mut *tx)
    .await?;
    if !subscriptions.is_empty() {
        sqlx::query(
            "UPDATE payment.subscription SET updated_at = now(), ended_at = coalesce(ended_at, now()),
                 status = CASE WHEN status = 'expected' THEN 'never_started' ELSE 'canceled' END
             WHERE id = ANY($1)",
        )
        .bind(&subscriptions)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE payment.account SET retired_at = now(), updated_at = now() WHERE id = $1")
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    let mut ended = live;
    ended.extend(subscriptions);
    let details = json!({ "account": account, "reason": reason, "ended": ended });
    let entry = audit_entry(
        ACCOUNT,
        row.id,
        by.staff(),
        "payments.account_retired",
        details,
    );
    append_audit_log_to_table(&mut *tx, audit, entry).await?;
    tx.commit().await?;
    Ok(())
}
