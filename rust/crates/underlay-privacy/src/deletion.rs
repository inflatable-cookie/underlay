//! What a product says about deleting people, and the code that clears a class which its
//! register alone cannot.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use thiserror::Error;
use underlay_auth::accounts::{forget_account, AccountRecords};
use underlay_db::DeleteRefused;
use uuid::Uuid;

use crate::class::{Class, OnBlank, OnDelete, Period};
use crate::error::PrivacyError;
use crate::register::Register;
use crate::requests::KnownAs;
use crate::settings::StartError;
use crate::Privacy;

/// How long one call to a part or the product may take. Some are made with locks held. Tests
/// wait less for one that hangs, but long enough for a busy database to answer the others.
const PART_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 60 });
pub(crate) const STILL_CHARGING: &str = "still_charging";
pub(crate) const TIMED_OUT: &str = "timed_out";

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Who approves a deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// Nobody, unless there is a [`Concern`]. The cooling-off is then at least 3 days.
    Nobody,
    OnePerson,
}

/// What [`Privacy::allow_deletions`] needs. Begin with [`DeletionSettings::new`] and change
/// what your app needs.
pub struct DeletionSettings {
    pub approval: Approval,
    /// How long someone can change their mind: 0 to 14 days, and at least 3 if
    /// nobody approves. 7 unless you change it.
    pub cooling_off_days: u32,
    /// The code that clears each class which its own register cannot, and that stops what
    /// is waiting to happen. Sign-in is built in.
    pub parts: Vec<Arc<dyn Part>>,
    /// Who is deleted because their time is up.
    pub people: Vec<PeopleRule>,
    pub product: Arc<dyn DeletionProduct>,
}

/// Such as "delete members two years after they leave".
#[derive(Debug, Clone)]
pub struct PeopleRule {
    /// Stored in requests and runs. No class may have the same name.
    pub name: &'static str,
    /// SQL that gives `person_id` and `left_at` for everyone this could be about. The
    /// period counts from `left_at`, or from their newest session or closed request if
    /// that is later. A sign-in older than any session you keep is yours to know.
    pub due: &'static str,
    pub after: Period,
}

/// Someone who is being deleted, or is about to be. It cannot be printed.
#[derive(Clone)]
pub struct Leaving {
    pub request: Uuid,
    /// None for someone with no account.
    pub person: Option<Uuid>,
    /// Their account's address is one of these.
    pub known_as: Vec<KnownAs>,
    /// The start is being repeated after a restore. Refuse nothing that was allowed the
    /// first time.
    pub restoring: bool,
    /// Contract 061's.
    #[cfg_attr(
        not(feature = "messages"),
        expect(dead_code, reason = "only messages need it")
    )]
    pub(crate) erasure: Uuid,
}

/// Why a person must approve this deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Concern {
    /// Such as `open_dispute`.
    pub code: &'static str,
    /// When it was recorded. An approval covers only what is over a minute older.
    pub since: DateTime<Utc>,
}

/// Something to remove outside this database, such as a customer at a payment provider.
/// It cannot be printed.
pub struct OutsideId {
    /// A class with no tables, that the same part has.
    pub class: &'static str,
    pub id: String,
}

/// Why a part could not do it. It is tried again.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PartError {
    #[error("privacy.still_charging: something could still charge this person")]
    StillCharging,
    #[error(transparent)]
    Refused(#[from] DeleteRefused),
    /// A fixed code. It is stored, so it must never say what a row holds.
    #[error("privacy.part_failed: {0}")]
    Failed(&'static str),
}

impl From<sqlx::Error> for PartError {
    fn from(error: sqlx::Error) -> Self {
        Self::Refused(error.into())
    }
}

impl From<PartError> for PrivacyError {
    fn from(error: PartError) -> Self {
        match error {
            PartError::StillCharging => Self::Part(STILL_CHARGING),
            PartError::Refused(refused) => Self::Refused(refused),
            PartError::Failed(code) => Self::Part(code),
        }
    }
}

/// Code that a deletion needs beside the register. Every call may be repeated, and must
/// then change nothing. Someone with no rows is not an error.
///
/// A call given a connection is in a transaction that holds locks. Take only this part's
/// own, and call nobody outside.
#[async_trait]
pub trait Part: Send + Sync {
    /// Classes this clears. One with tables goes through [`clear`](Self::clear), and one
    /// without through [`clear_outside`](Self::clear_outside). May be empty.
    fn classes(&self) -> Vec<&'static str>;

    /// Why a person must approve this one.
    async fn concerns(&self, _: &mut PgConnection, _: &Leaving) -> Result<Vec<Concern>, PartError> {
        Ok(Vec::new())
    }

    /// Other addresses on their rows, for staff to look at. One may be a typing mistake.
    async fn addresses(&self, _: &mut PgConnection, _: Uuid) -> Result<Vec<String>, PartError> {
        Ok(Vec::new())
    }

    /// Outside any transaction, before the start: cancel what could still charge. Delete
    /// nothing. It is called again before payments are cleared.
    async fn prepare(&self, _: &Leaving) -> Result<(), PartError> {
        Ok(())
    }

    /// Asked with the account locked, just before the start. Reads only.
    async fn ready(&self, _: &mut PgConnection, _: &Leaving) -> Result<(), PartError> {
        Ok(())
    }

    /// In the start: stop what is waiting to happen for them. Lock no payment. Returns
    /// what will be needed to delete copies elsewhere.
    async fn stop(&self, _: &mut PgConnection, _: &Leaving) -> Result<Vec<OutsideId>, PartError> {
        Ok(Vec::new())
    }

    /// Clear one class, and say how many rows of each table changed. No hold keeps any.
    async fn clear(
        &self,
        _: &mut PgConnection,
        _class: &str,
        _: &Leaving,
    ) -> Result<BTreeMap<String, i64>, PartError> {
        Err(PartError::Failed("cannot_clear"))
    }

    /// Outside any transaction: delete a provider's copy. "Already gone" is a success.
    async fn clear_outside(&self, _class: &str, _id: &str) -> Result<(), PartError> {
        Err(PartError::Failed("cannot_clear"))
    }
}

/// A warning to send before a deletion. It cannot be printed.
pub struct Warning {
    /// The reference to give.
    pub request: Uuid,
    /// Version of the request used to approve this plan.
    pub version: i32,
    pub person: Option<Uuid>,
    /// Send it to each of these. One may belong to a thief, and another to the real person.
    pub to: Vec<String>,
    pub cooling_off_days: u32,
}

/// What only the product can do for a deletion.
#[async_trait]
pub trait DeletionProduct: Send + Sync {
    /// Queue the warning as contract 061's messages, and return their IDs. If nobody can
    /// be told, return none: a person must then approve.
    ///
    /// # Errors
    ///
    /// Nothing is approved, and it is tried again.
    async fn warn(&self, conn: &mut PgConnection, warning: Warning) -> Result<Vec<Uuid>, BoxError>;

    /// The addresses this account gave up since then.
    ///
    /// # Errors
    ///
    /// Nothing is approved, and it is tried again.
    async fn replaced_addresses(
        &self,
        conn: &mut PgConnection,
        person: Uuid,
        since: DateTime<Utc>,
    ) -> Result<Vec<String>, BoxError>;

    /// Put them on your list of deleted people, if you still import any or let someone
    /// claim an old account. Take the list's lock alone, first.
    ///
    /// # Errors
    ///
    /// Another live record has the same address or old ID. Nothing is deleted, and staff
    /// decide. Never refuse while [`Leaving::restoring`].
    async fn before_delete(&self, _: &mut PgConnection, _: &Leaving) -> Result<(), BoxError> {
        Ok(())
    }
}

/// A part that hangs or panics must stop neither the job nor the other classes.
pub(crate) async fn call<T, E: Into<PartError>>(
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, PartError> {
    match tokio::time::timeout(PART_WAIT, AssertUnwindSafe(work).catch_unwind()).await {
        Ok(Ok(done)) => done.map_err(Into::into),
        Ok(Err(_)) => Err(PartError::Failed("panicked")),
        Err(_) => Err(PartError::Failed(TIMED_OUT)),
    }
}

/// The same for the product's own code.
pub(crate) async fn ask_product<T>(
    code: &'static str,
    work: impl Future<Output = Result<T, BoxError>>,
) -> Result<T, PartError> {
    let work = work.map(|done| {
        done.map_err(|error| {
            // It may quote a row, so only its code is kept.
            tracing::warn!(code, "the product refused or failed");
            drop(error);
            PartError::Failed(code)
        })
    });
    call(work).await
}

impl Privacy {
    /// Let requests to be deleted go ahead. Call it once at start-up, after the parts that
    /// were given this [`Privacy`] have started. Until then they wait.
    ///
    /// # Errors
    ///
    /// A setting is wrong, a class has no code that could clear it, or it was called before.
    pub fn allow_deletions(&self, mut settings: DeletionSettings) -> Result<(), StartError> {
        settings.parts.push(Arc::new(SignIn(
            { self.register().classes() }
                .filter(|class| account_records(class.name).is_some() && is_cleared(class))
                .map(|class| class.name)
                .collect(),
        )));
        // Mail stops before anything else does.
        settings.parts.sort_by_key(|part| {
            let mut classes = part.classes().into_iter();
            !classes.any(|class| class.starts_with("delivery."))
        });
        settings.check(self.register())?;
        let set = self.set_deletions(settings);
        set.map_err(|_| StartError::Settings("allow_deletions was called before"))
    }
}

/// Does a deletion change anything in it?
pub(crate) fn is_cleared(class: &Class) -> bool {
    matches!(class.on_delete, OnDelete::Delete | OnDelete::Blank)
        && !class.name.starts_with("privacy.")
}

impl DeletionSettings {
    /// Someone has 7 days to change their mind. There are no parts yet, and nobody is
    /// deleted because their time is up.
    pub fn new(approval: Approval, product: Arc<dyn DeletionProduct>) -> Self {
        Self {
            approval,
            cooling_off_days: 7,
            parts: Vec::new(),
            people: Vec::new(),
            product,
        }
    }

    pub(crate) fn part_of(&self, class: &str) -> Option<&dyn Part> {
        let part = { self.parts.iter() }.find(|part| part.classes().contains(&class));
        part.map(AsRef::as_ref)
    }

    pub(crate) fn rule(&self, name: &str) -> Option<&PeopleRule> {
        self.people.iter().find(|rule| rule.name == name)
    }

    pub(crate) fn cooling_off(&self) -> chrono::Duration {
        chrono::Duration::days(self.cooling_off_days.into())
    }

    fn check(&self, register: &Register) -> Result<(), StartError> {
        let wrong = |problem| Err(StartError::Settings(problem));
        let least = if self.approval == Approval::Nobody {
            3
        } else {
            0
        };
        if !(least..=14).contains(&self.cooling_off_days) {
            return wrong("cooling off takes at most 14 days, and at least 3 if nobody approves");
        }
        let mut claimed = BTreeSet::new();
        for name in self.parts.iter().flat_map(|part| part.classes()) {
            if !register.class(name).is_some_and(is_cleared) {
                return wrong("a part clears a class that the register does not have or keeps");
            }
            if !claimed.insert(name) {
                return wrong("two parts clear one class");
            }
        }
        let entries = register.entries();
        for class in register.classes().filter(|class| is_cleared(class)) {
            let mut columns = { entries.iter() }
                .filter(|entry| entry.is_class(class.name))
                .flat_map(|entry| &entry.columns);
            let needs_code = class.tables.is_empty()
                || class.name.starts_with("delivery.")
                || columns.any(|(_, column)| column.on_blank == Some(OnBlank::OwnCode));
            if needs_code && !claimed.contains(class.name) {
                return wrong("no part clears a class that needs its own code");
            }
        }
        let mut names = BTreeSet::new();
        for rule in &self.people {
            if register.knows(rule.name) || !names.insert(rule.name) {
                return wrong("a rule about people has the name of a class or another rule");
            }
            if matches!(rule.after, Period::Days(0) | Period::Months(0)) {
                return wrong("a rule about people has no period");
            }
        }
        Ok(())
    }
}

impl Register {
    /// Changes when what a deletion does with any class does.
    pub(crate) fn deletion_rules(&self) -> Vec<u8> {
        let mut rules: Vec<String> = { self.classes() }
            .map(|class| format!("{} {:?} {:?}", class.name, class.on_delete, class.after))
            .collect();
        for entry in self.entries() {
            let (Some(class), table) = (entry.class, entry.table) else {
                continue;
            };
            let columns = { entry.columns.iter() }
                .map(|(_, c)| format!("{} {:?} {:?} {:?}", c.name, c.kind, c.on_blank, c.about));
            let columns: BTreeSet<_> = columns.collect();
            rules.push(format!(
                "{} {} {:?} {:?} {:?} {} {} {columns:?}",
                class.name,
                table.name,
                table.leads_to,
                table.also,
                table.condition,
                table.deletes_rows,
                table.owns_rows,
            ));
        }
        rules.sort();
        let mut hash = Sha256::new();
        for rule in rules {
            hash.update(rule);
            hash.update([0]);
        }
        hash.finalize().to_vec()
    }
}

/// Contract 030, one class at a time.
struct SignIn(Vec<&'static str>);

#[async_trait]
impl Part for SignIn {
    fn classes(&self) -> Vec<&'static str> {
        self.0.clone()
    }

    async fn clear(
        &self,
        conn: &mut PgConnection,
        class: &str,
        who: &Leaving,
    ) -> Result<BTreeMap<String, i64>, PartError> {
        let what = account_records(class).ok_or(PartError::Failed("cannot_clear"))?;
        let Some(person) = who.person else {
            return Ok(BTreeMap::new());
        };
        let cleared = forget_account(conn, person.into(), what).await;
        let cleared = cleared.map_err(|_| PartError::Failed("sign_in_failed"))?;
        Ok(count(cleared))
    }
}

fn account_records(class: &str) -> Option<AccountRecords> {
    Some(match class {
        "auth.records" => AccountRecords::Records,
        "auth.methods" => AccountRecords::Methods,
        "auth.challenges" => AccountRecords::Challenges,
        "auth.account" => AccountRecords::Account,
        _ => return None,
    })
}

fn count(rows: BTreeMap<&'static str, u64>) -> BTreeMap<String, i64> {
    { rows.into_iter() }
        .filter(|(_, rows)| *rows > 0)
        .map(|(table, rows)| (table.to_owned(), i64::try_from(rows).unwrap_or(i64::MAX)))
        .collect()
}
