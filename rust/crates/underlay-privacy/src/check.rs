//! Compare the register with the real database.

use std::collections::BTreeSet;
use std::fmt;

use sqlx::{AssertSqlSafe, Connection, PgConnection};

use crate::catalog::{Catalog, ForeignKey};
use crate::class::{
    About, Also, CanHold, Class, Export, Kind, LeadsTo, Limit, OnBlank, OnDelete, Period,
};
use crate::clear::whom_about;
use crate::register::{leads_to_person, Entry, Register};
use crate::rows::{condition, hangs_on, quote};

/// One thing to put right. It names a table, column or class, never a row or
/// what a row holds.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub at: String,
    pub problem: Problem,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.problem.text())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Problem {
    NotListed,
    Gone,
    Undecided,
    TwoOwners,
    NoOwner,
    WrongPlace,
    UnknownClass,
    OrderLoops,
    LeadsToNobody,
    PersonalInPlain,
    NeverExported,
    BlankHasNoValue,
    BlankedTwiceClashes,
    KeyDeletesRows,
    KeyChangesRows,
    KeyBlocksForEver,
    KeyOutOfOrder,
    KeyToOtherPerson,
    KeyHoldNotShared,
    FileInJson,
    SecondPersonMisplaced,
    SecondPersonNeverApplies,
    TakesAnothersWay,
}

impl Problem {
    pub const fn text(self) -> &'static str {
        match self {
            Self::NotListed => "is in the database but not in the register",
            Self::Gone => "is in the register but not in the database",
            Self::Undecided => "has a decision nobody has made",
            Self::TwoOwners => "is claimed twice",
            Self::NoOwner => "has columns listed, but no part owns its rows",
            Self::WrongPlace => {
                "is another part's table: join a row its owner deletes, or blank your own \
                 columns on one that stays"
            }
            Self::UnknownClass => "is named, but no part has that class",
            Self::OrderLoops => "waits for itself",
            Self::LeadsToNobody => "does not lead to a person, so it cannot be cleared for one",
            Self::PersonalInPlain => "is personal, but its table is in no class",
            Self::NeverExported => "is marked for export, but its type is never exported",
            Self::BlankHasNoValue => "cannot be blanked: it needs a null or a fixed default",
            Self::BlankedTwiceClashes => "is a unique rule that two blanked rows would break",
            Self::KeyDeletesRows => "is a key that would delete rows without asking",
            Self::KeyChangesRows => "is a key that would edit a held row, and is not MayLose",
            Self::KeyBlocksForEver => "is a key that stays, so the row it points at cannot go",
            Self::KeyOutOfOrder => "is a key to a class that does not list this one in its order",
            Self::KeyToOtherPerson => {
                "is a key to a row that may be another person's, so one could block the other"
            }
            Self::KeyHoldNotShared => {
                "is a key from a class that can be held to one that its hold does not keep: let \
                 that one be held, and list this class in its order"
            }
            Self::SecondPersonMisplaced => {
                "names a second person, which needs a first in another column, rows that stay \
                 when either goes, and no other table that leads through it"
            }
            Self::SecondPersonNeverApplies => {
                "names a second person by a condition that does not run, or can never be true"
            }
            Self::TakesAnothersWay => {
                "says whose another class's columns are, and is blanked for someone else: name it \
                 as the second person of the class that blanks it"
            }
            Self::FileInJson => "has a storage key inside JSON: give it a column of its own",
        }
    }
}

#[derive(Default)]
struct Findings(BTreeSet<Finding>);

impl Findings {
    fn add(&mut self, problem: Problem, at: impl Into<String>) {
        let at = at.into();
        self.0.insert(Finding { at, problem });
    }

    fn add_if(&mut self, wrong: bool, problem: Problem, at: impl Into<String>) {
        if wrong {
            self.add(problem, at);
        }
    }
}

impl Register {
    /// Everything that stops this register being true of this database, in
    /// order. A product's tests fail unless it is empty. Reads the catalogue,
    /// never a row.
    ///
    /// # Errors
    ///
    /// The catalogue could not be read.
    pub async fn check(&self, conn: &mut PgConnection) -> Result<Vec<Finding>, sqlx::Error> {
        let catalog = Catalog::read(&mut *conn).await?;
        let entries = self.entries();
        let mut found = Findings::default();
        self.check_classes(&mut found);
        check_listed(self, &entries, &catalog, &mut found);
        check_owners(self, &entries, &mut found);
        for entry in &entries {
            check_entry(&entries, entry, &mut found);
            let never = self.points_at_nothing(&entries, entry, &catalog);
            found.add_if(never, Problem::Undecided, entry.table.name);
            check_blank(entry, &catalog, &mut found);
            check_way(&entries, entry, &catalog, &mut found);
            check_json(entry, &catalog, &mut found);
            if let Some(also) = entry.table.also {
                check_second(&entries, entry, also, &mut found);
                let table = entry.table.name;
                let is_there = catalog.has_column(table, also.person);
                found.add_if(!is_there, Problem::Gone, format!("{table}.{}", also.person));
                let dead = is_there && !can_apply(conn, entry, also).await?;
                found.add_if(dead, Problem::SecondPersonNeverApplies, table);
            }
        }
        for key in &catalog.foreign_keys {
            self.check_key(&entries, key, &mut found);
        }
        Ok(found.0.into_iter().collect())
    }

    /// Must `earlier` be cleared before `later`, directly or through others?
    pub(crate) fn is_before(&self, earlier: &str, later: &str) -> bool {
        let mut seen = BTreeSet::new();
        let mut next = vec![later];
        while let Some(class) = next.pop().and_then(|name| self.class(name)) {
            for name in class.after.iter().chain(self.led_through(class.name)) {
                if *name == earlier {
                    return true;
                }
                if seen.insert(*name) && self.class(name).is_some() {
                    next.push(name);
                }
            }
        }
        false
    }

    fn check_classes(&self, found: &mut Findings) {
        let mut views = BTreeSet::new();
        for view in self.classes().flat_map(|class| &class.views) {
            found.add_if(!views.insert(view), Problem::TwoOwners, *view);
        }
        let mut names = BTreeSet::new();
        for class in self.classes() {
            let at = class.name;
            found.add_if(!names.insert(at), Problem::TwoOwners, at);
            found.add_if(is_undecided(class), Problem::Undecided, at);
            found.add_if(self.is_before(at, at), Problem::OrderLoops, at);
            for name in &class.after {
                found.add_if(self.class(name).is_none(), Problem::UnknownClass, *name);
            }
            if let Limit::WithRow(name) = class.limit {
                found.add_if(self.class(name).is_none(), Problem::UnknownClass, name);
                found.add_if(self.never_goes(class), Problem::OrderLoops, at);
            }
        }
        for (class, _) in &self.old_names {
            found.add_if(self.class(class).is_none(), Problem::UnknownClass, *class);
        }
    }

    /// Does each class go with a row of the next, round in a circle?
    fn never_goes(&self, class: &Class) -> bool {
        let mut limit = class.limit;
        for _ in self.classes() {
            match limit {
                Limit::WithRow(name) if name == class.name => return true,
                Limit::WithRow(name) => match self.class(name) {
                    Some(next) => limit = next.limit,
                    None => return false,
                },
                _ => return false,
            }
        }
        false
    }

    /// Should its rows go with another's, and does no key say which? They would stay for
    /// ever.
    fn points_at_nothing(
        &self,
        entries: &[Entry<'_>],
        entry: &Entry<'_>,
        catalog: &Catalog,
    ) -> bool {
        let table = entry.table;
        let known = |class: &Class| {
            matches!(class.limit, Limit::WithRow(name) if self.class(name).is_some())
                && !self.never_goes(class)
        };
        let is_there = catalog.tables.iter().any(|found| found.name == table.name);
        if !entry.class.is_some_and(known) || !table.owns_rows || !is_there {
            return false;
        }
        let leads = matches!(table.leads_to, LeadsTo::Row { key, table }
            if hangs_on(entries, &catalog.foreign_keys, entry, &[key], table));
        let mut keys = catalog.foreign_keys.iter();
        let by_key = keys.any(|key| {
            let columns: Vec<_> = key.columns.iter().map(String::as_str).collect();
            key.table_name == table.name
                && hangs_on(entries, &catalog.foreign_keys, entry, &columns, &key.target)
        });
        !leads && !by_key
    }

    fn goes_by_time(&self, class: &Class) -> bool {
        let mut current = class;
        for _ in self.classes() {
            match current.limit {
                Limit::After(_) => return true,
                Limit::WithRow(name) => match self.class(name) {
                    Some(next) => current = next,
                    None => return false,
                },
                _ => return false,
            }
        }
        false
    }

    /// The table of foreign keys in contract 063.
    fn check_key(&self, entries: &[Entry<'_>], key: &ForeignKey, found: &mut Findings) {
        let at = format!("{}.{}", key.table_name, key.columns.join("+"));
        for from in entries.iter().filter(|e| e.table.name == key.table_name) {
            let columns: Vec<_> = key.columns.iter().filter_map(|c| from.column(c)).collect();
            let targets = entries
                .iter()
                .filter(|to| to.table.name == key.target && to.table.owns_rows);
            let Some(a) = from.class else {
                let personal = { targets }.any(|to| to.class.is_some());
                found.add_if(personal, Problem::PersonalInPlain, &at);
                continue;
            };
            if columns.is_empty() {
                continue;
            }
            let may_lose = columns.iter().any(|column| column.kind == Kind::MayLose);
            let hangs_on = matches!(from.table.leads_to, LeadsTo::Row { key: by, table }
                if table == key.target && key.columns.iter().any(|column| column == by));
            let same_class = columns.iter().any(|column| column.same_class);
            let same_person = hangs_on || columns.iter().any(|column| column.same_person);
            // What deleting the other row would do to this one.
            let refused = match key.on_delete.as_str() {
                "c" => Some((true, Problem::KeyDeletesRows)),
                "n" | "d" => Some((!may_lose, Problem::KeyChangesRows)),
                _ => None,
            };
            let targets: Vec<_> = targets.filter_map(|to| Some((to, to.class?))).collect();
            if let (true, Some((wrong, problem))) = (targets.is_empty(), refused) {
                found.add_if(wrong, problem, &at);
            }

            let stays_inside = same_class && targets.iter().any(|(_, b)| b.name == a.name);
            // Nobody's deletion waits for such a class, and no hold can be on it. One
            // table that names people is enough for a deletion to wait.
            let by_time_only = matches!((a.limit, a.hold), (Limit::After(_), CanHold::No { .. }))
                && { entries.iter().filter(|e| e.is_class(a.name)) }
                    .all(|e| !leads_to_person(entries, e.table));
            for (to, b) in targets {
                let own = b.name == a.name;
                let target_goes = to.on_delete() == Some(OnDelete::Delete);
                let target_blanked = to.on_delete() == Some(OnDelete::Blank);
                let only_blanked = target_blanked && matches!(b.limit, Limit::None { .. });
                // Both rows go together, unless only the target is deleted.
                let left_behind = target_goes && from.on_delete() != Some(OnDelete::Delete);
                let together = own && same_person && !left_behind;
                let kept_timed = refused.is_none()
                    && !from.table.untimed
                    && !to.table.untimed
                    && matches!(from.on_delete(), Some(OnDelete::Keep { .. }))
                    && matches!(to.on_delete(), Some(OnDelete::Keep { .. }))
                    && self.goes_by_time(b)
                    && match (a.limit, b.limit) {
                        (Limit::After(a), Limit::After(b)) => period_no_longer(a, b),
                        (Limit::WithRow(name), _) => name == b.name && hangs_on,
                        _ => false,
                    };
                let waits = own && by_time_only && refused.is_none();
                if only_blanked || together || waits || (stays_inside && !own) {
                    continue;
                }
                if let Some((wrong, problem)) = refused {
                    found.add_if(wrong, problem, &at);
                    continue;
                }
                let deletes = target_goes || matches!(b.limit, Limit::After(_) | Limit::WithRow(_));
                if !deletes {
                    continue;
                }
                let clears_key = columns.iter().any(|column| column.is_blanked());
                let lets_go = match from.on_delete() {
                    Some(OnDelete::Delete) => true,
                    Some(OnDelete::Blank) => clears_key,
                    _ => false,
                };
                found.add_if(!lets_go && !kept_timed, Problem::KeyBlocksForEver, &at);
                let ordered = own || self.is_before(a.name, b.name);
                found.add_if(!ordered, Problem::KeyOutOfOrder, &at);
                let other = !same_person && !target_blanked && !kept_timed;
                found.add_if(other, Problem::KeyToOtherPerson, &at);
                let is_kept = || self.kept_with(b).iter().any(|one| one.name == a.name);
                let unshared = a.hold == CanHold::Yes && (b.hold != CanHold::Yes || !is_kept());
                found.add_if(unshared, Problem::KeyHoldNotShared, &at);
            }
        }
    }
}

// Calendar months vary in length; mixed units pass only when their ordering is certain.
fn period_no_longer(a: Period, b: Period) -> bool {
    match (a, b) {
        (Period::Days(a), Period::Days(b)) | (Period::Months(a), Period::Months(b)) => a <= b,
        (Period::Days(a), Period::Months(b)) => u64::from(a) <= u64::from(b) * 28,
        (Period::Months(a), Period::Days(b)) => u64::from(a) * 31 <= u64::from(b),
    }
}

/// A reason with no words is no reason.
fn is_undecided(class: &Class) -> bool {
    let blank = |reason: &str| reason.trim().is_empty();
    let on_delete = match class.on_delete {
        OnDelete::Unsorted => true,
        OnDelete::Keep { reason } => blank(reason),
        _ => false,
    };
    let limit = match class.limit {
        Limit::Unsorted => true,
        Limit::None { why } => blank(why),
        _ => false,
    };
    let export = match class.export {
        Export::Unsorted => true,
        Export::LeftOut { why } => blank(why),
        Export::Marked => false,
    };
    let hold = match class.hold {
        CanHold::Unsorted => true,
        CanHold::No { why } => blank(why),
        CanHold::Yes => false,
    };
    on_delete || limit || export || hold
}

/// Everything in the database is in the register, and the other way round.
fn check_listed(
    register: &Register,
    entries: &[Entry<'_>],
    catalog: &Catalog,
    found: &mut Findings,
) {
    for table in &catalog.tables {
        let name = &table.name;
        let listed = if table.is_view {
            register.classes().any(|c| c.views.contains(&name.as_str()))
        } else {
            entries.iter().any(|entry| entry.table.name == name)
        };
        found.add_if(!listed, Problem::NotListed, name);
    }
    let is_there = |name: &str, view: bool| {
        catalog
            .tables
            .iter()
            .any(|table| table.name == name && table.is_view == view)
    };
    for view in register.classes().flat_map(|class| &class.views) {
        found.add_if(!is_there(view, true), Problem::Gone, *view);
    }
    for joined in register.parts.iter().flat_map(|part| &part.joined) {
        found.add_if(!is_there(joined.name, false), Problem::Gone, joined.name);
    }

    for entry in entries {
        let table = entry.table;
        if !is_there(table.name, false) {
            found.add(Problem::Gone, table.name);
            continue;
        }
        let named = match table.leads_to {
            LeadsTo::Person(column) => vec![column],
            LeadsTo::PersonOrAddress {
                person,
                address,
                written_at,
            } => vec![person, address, written_at],
            LeadsTo::Row { key, .. } => vec![key],
            LeadsTo::Nobody | LeadsTo::Unsorted => Vec::new(),
        };
        let listed = entry.columns.iter().map(|(_, column)| column.name);
        for column in listed.chain(named).chain(table.counts_from) {
            let gone = !catalog.has_column(table.name, column);
            found.add_if(gone, Problem::Gone, format!("{}.{column}", table.name));
        }

        if !table.owns_rows {
            continue;
        }
        // A class sharing a table must list all of it, because its rows have
        // every column.
        let others = || {
            entries
                .iter()
                .filter(|e| e.table.name == table.name && !e.table.owns_rows)
        };
        for column in catalog.columns_of(table.name) {
            let listed = entry.column(&column.name).is_some()
                || others().any(|other| other.column(&column.name).is_some());
            let at = format!("{}.{}", table.name, column.name);
            found.add_if(!listed, Problem::NotListed, at);
        }
        let triggers = || {
            let real = catalog.delete_triggers.iter();
            real.filter(|trigger| trigger.table_name == table.name)
        };
        for trigger in triggers() {
            let listed = table.delete_triggers.contains(&trigger.name.as_str());
            let at = format!("{} trigger {}", table.name, trigger.name);
            found.add_if(!listed, Problem::NotListed, at);
        }
        for name in &table.delete_triggers {
            let gone = !triggers().any(|trigger| trigger.name == *name);
            found.add_if(
                gone,
                Problem::Gone,
                format!("{} trigger {name}", table.name),
            );
        }
    }
}

/// One part owns each table's rows, and one each column.
fn check_owners(register: &Register, entries: &[Entry<'_>], found: &mut Findings) {
    for (index, one) in entries.iter().enumerate() {
        let table = one.table.name;
        for (place, (_, column)) in one.columns.iter().enumerate() {
            let mut before = one.columns[..place].iter();
            let twice = before.any(|(_, earlier)| earlier.name == column.name);
            found.add_if(
                twice,
                Problem::TwoOwners,
                format!("{table}.{}", column.name),
            );
        }
        for two in entries[index + 1..]
            .iter()
            .filter(|two| two.table.name == table)
        {
            let both_own = one.table.owns_rows && two.table.owns_rows;
            let shared = one.part == two.part
                && one.table.condition.is_some()
                && two.table.condition.is_some();
            if both_own && shared {
                continue;
            }
            found.add_if(both_own, Problem::TwoOwners, table);
            for (_, column) in &one.columns {
                let twice = !both_own && two.column(column.name).is_some();
                found.add_if(
                    twice,
                    Problem::TwoOwners,
                    format!("{table}.{}", column.name),
                );
            }
        }

        let owners = |name: &str| -> Vec<_> {
            let owners = entries.iter();
            owners
                .filter(|e| e.table.name == name && e.table.owns_rows)
                .collect()
        };
        if !one.table.owns_rows {
            let owners = owners(table);
            found.add_if(owners.is_empty(), Problem::NoOwner, table);
            let kept = one.class.is_some_and(|class| {
                one.on_delete() != Some(OnDelete::Delete) && !matches!(class.limit, Limit::After(_))
            });
            let row_stays = !owners
                .iter()
                .any(|o| o.on_delete() == Some(OnDelete::Delete));
            found.add_if(!kept || !row_stays, Problem::WrongPlace, table);
            // A row that goes by time takes these columns along, so it must ask too.
            let can_hold = |class: Option<&Class>| class.is_some_and(|c| c.hold == CanHold::Yes);
            let goes = |owner: &Entry<'_>| {
                { owner.class }.is_some_and(|class| !matches!(class.limit, Limit::None { .. }))
            };
            let never_asks = { owners.iter() }.any(|o| goes(o) && !can_hold(o.class));
            let unshared = can_hold(one.class) && never_asks;
            found.add_if(unshared, Problem::KeyHoldNotShared, table);
        }
    }
    for joined in register.parts.iter().flat_map(|part| &part.joined) {
        let mut owners = entries
            .iter()
            .filter(|e| e.table.name == joined.name && e.table.owns_rows)
            .peekable();
        found.add_if(owners.peek().is_none(), Problem::NoOwner, joined.name);
        let row_stays =
            owners.any(|o| matches!(o.on_delete(), Some(OnDelete::Blank | OnDelete::Keep { .. })));
        found.add_if(row_stays, Problem::WrongPlace, joined.name);
    }
}

fn blanks(entry: &Entry<'_>) -> bool {
    entry.on_delete() == Some(OnDelete::Blank)
}

fn is_unsorted(kind: &Kind) -> bool {
    match kind {
        Kind::Unsorted => true,
        Kind::Json(keys) => keys.iter().any(|(_, kind)| is_unsorted(kind)),
        _ => false,
    }
}

/// The job that deletes files could not see that a row still names one.
fn hides_file(kind: &Kind) -> bool {
    let Kind::Json(keys) = kind else { return false };
    keys.iter()
        .any(|(_, kind)| matches!(kind, Kind::File { .. }) || hides_file(kind))
}

/// An export could not leave out keys that nobody has listed.
fn check_json(entry: &Entry<'_>, catalog: &Catalog, found: &mut Findings) {
    for (_, column) in entry.columns.iter().filter(|(_, column)| column.exported) {
        let table = entry.table.name;
        let is_json = matches!(catalog.type_of(table, column.name), Some("json" | "jsonb"));
        let unlisted =
            is_json && !matches!(column.kind, Kind::Json(_) | Kind::OwnDocument | Kind::Plain);
        let at = format!("{table}.{}", column.name);
        found.add_if(unlisted, Problem::Undecided, at);
    }
}

fn check_second(entries: &[Entry<'_>], entry: &Entry<'_>, also: Also, found: &mut Findings) {
    let table = entry.table;
    let first = match table.leads_to {
        LeadsTo::Person(column) => Some(column),
        LeadsTo::PersonOrAddress { person, .. } => Some(person),
        _ => None,
    };
    // For columns on another part's table, the owner may be the one that lists it. Two
    // owners each list all of it.
    let is_person = |name: &str| {
        let listed = { entries.iter() }.filter(|other| other.table.name == table.name);
        { listed.filter_map(|other| other.column(name)) }.all(|c| c.kind == Kind::Person)
    };
    for name in first.into_iter().chain([also.person]) {
        let at = format!("{}.{name}", table.name);
        found.add_if(!is_person(name), Problem::Undecided, at);
    }
    let has_first = match table.leads_to {
        LeadsTo::Row { .. } => leads_to_person(entries, table),
        _ => first.is_some_and(|first| first != also.person),
    };
    // Neither may delete a row that is the other's too.
    let stays = !matches!(entry.on_delete(), Some(OnDelete::Delete) | None);
    // Nobody could say whose a row that hangs on this one is.
    let leads_on = entries.iter().any(|other| {
        matches!(other.table.leads_to, LeadsTo::Row { table: next, .. } if next == table.name)
    });
    let misplaced = !has_first || !stays || leads_on;
    found.add_if(misplaced, Problem::SecondPersonMisplaced, table.name);
}

/// Does the condition run, and could a row meet it? Postgres answers from the condition and
/// the table's own rules, and reads no row.
async fn can_apply(
    conn: &mut PgConnection,
    entry: &Entry<'_>,
    also: Also,
) -> Result<bool, sqlx::Error> {
    let mut tx = conn.begin().await?;
    sqlx::query("SET LOCAL constraint_exclusion = on")
        .execute(&mut *tx)
        .await?;
    let sql = format!(
        "EXPLAIN SELECT FROM {} WHERE ({}) AND ({}) AND {} IS NOT NULL",
        quote(entry.table.name),
        condition(entry.table),
        also.when,
        quote(also.person),
    );
    let plan: Result<Vec<String>, _> = sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_all(&mut *tx)
        .await;
    tx.rollback().await?;
    match plan {
        Ok(plan) => Ok(!plan
            .iter()
            .any(|line| line.contains("One-Time Filter: false"))),
        Err(sqlx::Error::Database(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Each decision about a table and its columns is made, and they agree.
fn check_entry(entries: &[Entry<'_>], entry: &Entry<'_>, found: &mut Findings) {
    let table = entry.table;
    if let Some(class) = entry.class {
        let undecided = table.leads_to == LeadsTo::Unsorted;
        let clash = table.deletes_rows && matches!(class.on_delete, OnDelete::Keep { .. });
        found.add_if(clash, Problem::Undecided, table.name);
        found.add_if(undecided, Problem::Undecided, table.name);
        let clears = matches!(class.on_delete, OnDelete::Delete | OnDelete::Blank);
        let nobody = clears && !undecided && !leads_to_person(entries, table);
        found.add_if(nobody, Problem::LeadsToNobody, table.name);
        // Without its own date, a row must go with another row of its class.
        let dated = table.counts_from.is_some()
            || table.untimed
            || matches!(table.leads_to, LeadsTo::Row { table, .. }
                if entries.iter().any(|e| e.table.name == table && e.is_class(class.name)));
        let undated = matches!(class.limit, Limit::After(_)) && !dated;
        found.add_if(undated, Problem::Undecided, table.name);
        let marked = entry.columns.iter().any(|(_, column)| column.exported);
        let nobodys = class.export == Export::Marked && marked && !leads_to_person(entries, table);
        found.add_if(nobodys, Problem::LeadsToNobody, table.name);
    }

    for (_, column) in &entry.columns {
        let at = format!("{}.{}", table.name, column.name);
        found.add_if(is_unsorted(&column.kind), Problem::Undecided, &at);
        found.add_if(hides_file(&column.kind), Problem::FileInJson, &at);
        let private = matches!(column.kind, Kind::OthersText | Kind::Secret);
        found.add_if(private && column.exported, Problem::NeverExported, &at);
        let plain = column.kind == Kind::Plain;
        let whose = match table.also {
            Some(_) => column.exported && !plain && column.about.is_none(),
            None => column.about.is_some(),
        };
        found.add_if(whose, Problem::Undecided, &at);
        if entry.class.is_none() {
            found.add_if(!plain, Problem::PersonalInPlain, &at);
        } else if blanks(entry) {
            // Or a forgotten column would stay without anyone noticing.
            let forgotten = !plain && column.on_blank.is_none();
            found.add_if(forgotten, Problem::Undecided, &at);
        } else {
            found.add_if(column.is_blanked(), Problem::Undecided, &at);
        }
    }
}

/// Could something else than this person's deletion take away how the rows lead to them?
fn check_way(entries: &[Entry<'_>], entry: &Entry<'_>, catalog: &Catalog, found: &mut Findings) {
    let table = entry.table;
    let same_rows = entries.iter().filter(|other| {
        other.table.name == table.name && !(other.table.owns_rows && table.owns_rows)
    });
    for other in same_rows.filter(|other| blanks(other)) {
        for by in entry.leads_by() {
            let taken = other.column(by).is_some_and(|by| by.is_blanked());
            let wrong = taken && !other.leads_by().contains(&by);
            found.add_if(
                wrong,
                Problem::TakesAnothersWay,
                format!("{}.{by}", table.name),
            );
        }
    }
    let LeadsTo::Row { key, table: to } = table.leads_to else {
        return;
    };
    // The key may empty when the row it points at goes. Then this one must go along.
    let listed = entries
        .iter()
        .filter(|other| other.table.name == table.name);
    let may_lose =
        { listed.filter_map(|other| other.column(key)) }.any(|c| c.kind == Kind::MayLose);
    let empties = catalog.foreign_keys.iter().any(|fk| {
        fk.table_name == table.name
            && fk.target == to
            && fk.columns.iter().any(|column| column == key)
            && matches!(fk.on_delete.as_str(), "n" | "d")
    });
    // Columns on another part's row go with that row.
    let rows = || {
        { entries.iter() }.filter(|row| {
            row.table.name == table.name
                && row.table.owns_rows
                && (!table.owns_rows || std::ptr::eq(*row, entry))
        })
    };
    let goes_along = |row: &Entry<'_>, target: &Entry<'_>| {
        let undated = row.table.counts_from.is_none() && !row.table.untimed;
        undated
            && row.class.zip(target.class).is_some_and(|(ours, its)| {
                ours.name == its.name
                    || matches!(ours.limit, Limit::WithRow(name) if name == its.name)
            })
    };
    // One that is only ever blanked empties no key.
    let goes = |target: &&Entry<'_>| {
        let is_untimed = { target.class }.is_some_and(|c| matches!(c.limit, Limit::None { .. }));
        !(is_untimed && blanks(target))
    };
    let targets = { entries.iter() }.filter(|e| e.table.owns_rows && e.table.name == to);
    let left = { targets.filter(goes) }.any(|target| !rows().all(|row| goes_along(row, target)));
    let stays = (may_lose || empties) && left;
    let at = format!("{}.{key}", table.name);
    found.add_if(stays, Problem::LeadsToNobody, at);
}

/// Would clearing the marked columns fail?
fn check_blank(entry: &Entry<'_>, catalog: &Catalog, found: &mut Findings) {
    if !blanks(entry) {
        return;
    }
    let table = entry.table.name;
    let marked = |name: &str| entry.column(name).and_then(|column| column.on_blank);
    // Columns that every blanked row has alike, and columns that keep rows apart.
    let mut changed = BTreeSet::new();
    let mut nulled = BTreeSet::new();
    let mut distinct = BTreeSet::new();
    for column in catalog.columns_of(table) {
        let name = column.name.as_str();
        match marked(name) {
            Some(OnBlank::Cleared) => changed.insert(name),
            Some(OnBlank::OwnCode) => distinct.insert(name),
            _ => continue,
        };
        if marked(name) != Some(OnBlank::Cleared) {
            continue;
        }
        let is_json = entry
            .column(name)
            .is_some_and(|c| matches!(c.kind, Kind::Json(_)));
        let default = column.default_kind.as_str();
        if default == "worked_out" {
            found.add(Problem::BlankHasNoValue, format!("{table}.{name}"));
        } else if column.nullable && !is_json {
            nulled.insert(name);
        } else if default == "always_new" && !is_json {
            distinct.insert(name);
        } else if default == "none" && !is_json {
            found.add(Problem::BlankHasNoValue, format!("{table}.{name}"));
        }
        // On a row that still leads to them, nobody could tell a late value from a cleared
        // one. An account has no late row.
        let about = { entry.column(name) }.and_then(|c| whom_about(entry.table, c));
        let firsts = entry.table.leads_to.columns().into_iter();
        let firsts = firsts.filter(|_| about != Some(About::Second));
        let second = entry.table.also.map(|also| also.person);
        let second = second.filter(|_| about != Some(About::First));
        let goes = |by: &str| matches!(marked(by), Some(OnBlank::Cleared | OnBlank::OwnCode));
        let still_leads = table != "auth.users" && !firsts.chain(second).all(goes);
        if !column.nullable && column.default_changes && still_leads {
            found.add(Problem::BlankHasNoValue, format!("{table}.{name}"));
        }
    }

    let rules = || {
        let rules = catalog.unique_rules.iter();
        rules.filter(|rule| rule.table_name == table)
    };
    for rule in rules() {
        let has = |names: &BTreeSet<&str>, columns: &[String]| {
            columns.iter().any(|column| names.contains(column.as_str()))
        };
        // Another rule on columns that stay already keeps the rows apart.
        let kept_apart = rules().any(|other| {
            other.is_plain
                && (!rule.nulls_clash || other.nulls_clash)
                && !has(&changed, &other.key)
                && !has(&distinct, &other.key)
                && other.key.iter().all(|column| rule.key.contains(column))
        });
        let safe = !has(&changed, &rule.depends_on)
            || (has(&nulled, &rule.key) && !rule.nulls_clash)
            || has(&distinct, &rule.key)
            || kept_apart;
        found.add_if(
            !safe,
            Problem::BlankedTwiceClashes,
            format!("{table} rule {}", rule.name),
        );
    }
}
