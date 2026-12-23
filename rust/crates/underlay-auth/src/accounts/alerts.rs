//! Security alerts. They are stored behind the reply, so nothing about one shows.

use std::net::{IpAddr, Ipv6Addr};

use chrono::{DateTime, Utc};
use sqlx::Connection;
use underlay_core::{RawUuid, Uuid};

use super::limits::{source, Count};
use super::product::AccountProduct;
use super::refusal::{with_retry, Stop};
use super::service::Accounts;
use super::types::{Caller, FlowError, SecurityAlert, SecurityAlertKind};

/// How far back failures are counted, and how long the same alert is not repeated.
const WINDOW_MINUTES: i32 = 10;
const QUIET_MINUTES: i32 = 30;

/// Something that may be worth an alert.
#[derive(Clone)]
struct Sign {
    kind: SecurityAlertKind,
    scope_key: String,
    ip: Option<IpAddr>,
}

impl<P: AccountProduct> Accounts<P> {
    /// [`take`](Self::take) for a public request. One without an IP also raises an
    /// alert, because the product is not resolving addresses.
    pub(super) async fn take_public(
        &self,
        caller: &Caller,
        counts: &[Count],
    ) -> Result<(), FlowError> {
        if caller.ip.is_none() {
            self.raise_behind_the_reply(
                caller,
                vec![Sign {
                    kind: SecurityAlertKind::NoIpAddress,
                    scope_key: String::new(),
                    ip: None,
                }],
            )?;
        }
        self.take(counts).await
    }

    /// After a failed password sign-in has been recorded.
    pub(super) fn watch_failures(&self, caller: &Caller) -> Result<(), FlowError> {
        if caller.ip.is_none() {
            return Ok(());
        }
        let signs = [
            SecurityAlertKind::FailuresFromIp,
            SecurityAlertKind::ManyAccountsFromIp,
        ]
        .map(|kind| Sign {
            kind,
            scope_key: source(caller),
            ip: caller.ip,
        });
        self.raise_behind_the_reply(caller, signs.to_vec())
    }

    pub(super) fn password_of_suspended(
        &self,
        caller: &Caller,
        account: Uuid,
    ) -> Result<(), FlowError> {
        self.raise_behind_the_reply(
            caller,
            vec![Sign {
                kind: SecurityAlertKind::SuspendedAccountPassword,
                scope_key: account.to_string(),
                ip: caller.ip,
            }],
        )
    }

    fn raise_behind_the_reply(&self, caller: &Caller, signs: Vec<Sign>) -> Result<(), FlowError> {
        let held = self.parts()?.in_hand.hold();
        let accounts = self.clone();
        let request_id = caller.request_id.clone();
        tokio::spawn(async move {
            let _held = held;
            for sign in signs {
                let raised: Result<bool, FlowError> = with_retry!(accounts.try_raise_alert(&sign));
                let kind = sign.kind.as_str();
                match raised {
                    Ok(true) => tracing::warn!(%request_id, kind, "a security alert was raised"),
                    Ok(false) => {}
                    Err(error) => {
                        tracing::error!(%request_id, kind, %error, "a security alert was lost");
                    }
                }
            }
        });
        Ok(())
    }

    async fn try_raise_alert(&self, sign: &Sign) -> Result<bool, Stop> {
        let kind = sign.kind.as_str();
        let mut tx = self.open().await?;
        // Most signs are repeats, and those need no lock. The second look is with one.
        for locked in [false, true] {
            if locked {
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                    .bind(format!(
                        "auth.security_alert_event {kind} {}",
                        sign.scope_key
                    ))
                    .execute(&mut *tx)
                    .await?;
            }
            let recent: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM auth.security_alert_event \
                 WHERE alert_type = $1 AND scope_key = $2 \
                   AND created_at > clock_timestamp() - make_interval(mins => $3))",
            )
            .bind(kind)
            .bind(&sign.scope_key)
            .bind(QUIET_MINUTES)
            .fetch_one(&mut *tx)
            .await?;
            if recent {
                return Ok(false);
            }
        }

        let settings = self.settings.passwords();
        let (failed_attempts, distinct_accounts) = match (sign.kind, sign.ip) {
            (
                SecurityAlertKind::FailuresFromIp | SecurityAlertKind::ManyAccountsFromIp,
                Some(ip),
            ) => {
                let (first, last) = one_source(ip);
                let counted: (i64, i64) = sqlx::query_as(
                    "SELECT count(*), count(DISTINCT user_id) FROM auth.login_attempt \
                     WHERE ip_address BETWEEN $1::inet AND $2::inet AND NOT success \
                       AND attempted_at > clock_timestamp() - make_interval(mins => $3)",
                )
                .bind(first.to_string())
                .bind(last.to_string())
                .bind(WINDOW_MINUTES)
                .fetch_one(&mut *tx)
                .await?;
                counted
            }
            _ => (0, 0),
        };
        let enough = match sign.kind {
            SecurityAlertKind::FailuresFromIp => {
                failed_attempts >= i64::from(settings.alert_failures)
            }
            SecurityAlertKind::ManyAccountsFromIp => {
                distinct_accounts >= i64::from(settings.alert_accounts)
            }
            SecurityAlertKind::SuspendedAccountPassword | SecurityAlertKind::NoIpAddress => true,
        };
        if !enough {
            return Ok(false);
        }

        let (id, window_started_at, window_ended_at): (RawUuid, DateTime<Utc>, DateTime<Utc>) =
            sqlx::query_as(
                r#"
                INSERT INTO auth.security_alert_event (
                    created_at, alert_type, scope_key, ip_address, window_started_at,
                    window_ended_at, failed_attempts, distinct_user_count
                )
                SELECT now, $1, $2, $3::inet, now - make_interval(mins => $4), now, $5, $6
                FROM clock_timestamp() AS now
                RETURNING id, window_started_at, window_ended_at
                "#,
            )
            .bind(kind)
            .bind(&sign.scope_key)
            .bind(sign.ip.map(|ip| ip.to_canonical().to_string()))
            .bind(WINDOW_MINUTES)
            .bind(failed_attempts)
            .bind(distinct_accounts)
            .fetch_one(&mut *tx)
            .await?;
        let alert = SecurityAlert {
            id: id.into(),
            kind: sign.kind,
            scope_key: sign.scope_key.clone(),
            ip: sign.ip,
            failed_attempts,
            distinct_accounts,
            window_started_at,
            window_ended_at,
        };

        let mut savepoint = (*tx).begin().await?;
        match self.product.security_alert(&mut savepoint, &alert).await {
            Ok(()) => savepoint.commit().await?,
            Err(error) => {
                savepoint.rollback().await?;
                tracing::error!(kind, %error, "the product did not take a security alert");
            }
        }
        tx.commit().await?;
        Ok(true)
    }
}

/// The first and last address of what [`source`] counts as one.
fn one_source(ip: IpAddr) -> (IpAddr, IpAddr) {
    match ip.to_canonical() {
        ip @ IpAddr::V4(_) => (ip, ip),
        IpAddr::V6(ip) => {
            let host = u128::from(u64::MAX);
            let bits = ip.to_bits();
            (
                Ipv6Addr::from_bits(bits & !host).into(),
                Ipv6Addr::from_bits(bits | host).into(),
            )
        }
    }
}
