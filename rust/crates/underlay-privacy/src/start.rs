//! The start-up check. A register that does not match never stops the app.

use sqlx::PgConnection;

use crate::check::{Finding, Problem};
use crate::register::Register;
use crate::schema::{check_schema, SchemaCheckError};

/// Something staff must look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivacyAlert {
    /// The register does not match the database, so exports, starting a deletion
    /// and scheduled deletion are paused.
    RegisterDiffers(Vec<Finding>),
}

/// Where alerts go. It must reach a person.
pub trait AlertSink: Send + Sync {
    fn raise(&self, alert: PrivacyAlert);
}

/// The register, compared with the database when the app started.
#[derive(Debug, Clone)]
pub struct Privacy {
    register: Register,
    findings: Vec<Finding>,
}

impl Privacy {
    /// Compare the register with the database, and alert if they differ.
    ///
    /// They will differ after rolling back to a build older than the database,
    /// so that is never an error. See [`paused_by`](Self::paused_by).
    ///
    /// # Errors
    ///
    /// The `privacy` migration has not run, or the database could not be read.
    pub async fn start(
        conn: &mut PgConnection,
        register: Register,
        alerts: &dyn AlertSink,
    ) -> Result<Self, SchemaCheckError> {
        check_schema(conn).await?;
        let mut findings = register.check(conn).await?;
        findings.extend(unknown_classes(conn, &register).await?);
        if !findings.is_empty() {
            alerts.raise(PrivacyAlert::RegisterDiffers(findings.clone()));
        }
        Ok(Self { register, findings })
    }

    pub fn register(&self) -> &Register {
        &self.register
    }

    /// Why exports, starting a deletion and scheduled deletion must wait. Empty
    /// means they may run.
    pub fn paused_by(&self) -> &[Finding] {
        &self.findings
    }
}

/// Live holds and unfinished steps for a class this build does not know. The name
/// they give is left out, because it is what a row holds.
async fn unknown_classes(
    conn: &mut PgConnection,
    register: &Register,
) -> Result<Vec<Finding>, sqlx::Error> {
    let used: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT 'privacy.hold.class', class FROM privacy.hold WHERE ended_at IS NULL
         UNION ALL
         SELECT DISTINCT 'privacy.step.class', class FROM privacy.step WHERE state <> 'done'
         ORDER BY 1",
    )
    .fetch_all(conn)
    .await?;
    let known: std::collections::BTreeSet<_> = register
        .classes()
        .flat_map(|class| register.names_of(class.name))
        .collect();
    let mut findings: Vec<_> = used
        .into_iter()
        .filter(|(_, class)| !known.contains(class.as_str()))
        .map(|(at, _)| Finding {
            at,
            problem: Problem::UnknownClass,
        })
        .collect();
    findings.dedup();
    Ok(findings)
}
