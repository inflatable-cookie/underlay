//! The SQL that finds and counts one class's rows, made from the register.
//!
//! Every name comes from the register, and is quoted. Nothing a row holds is ever put
//! into the text.

use std::collections::BTreeSet;

use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use crate::catalog::{Catalog, ForeignKey};
use crate::class::{CanHold, Class, Kind, LeadsTo, Limit, Table};
use crate::holds::Held;
use crate::register::{Entry, Register};

const UUID: &str = "'^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'";

/// One class's old rows, counted at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OldRows {
    /// Every row of the class.
    pub total: i64,
    /// Older than the cutoff.
    pub found: i64,
    /// Of those, kept by a hold.
    pub held: i64,
    /// Of those not held, kept because another row needs them.
    pub blocked: i64,
    /// With no date, so nobody can say.
    pub undated: i64,
}

impl OldRows {
    pub(crate) fn deletable(&self) -> i64 {
        self.found - self.held - self.blocked
    }
}

pub(crate) struct Rows<'a> {
    pub(crate) class: &'a Class,
    pub(crate) entries: Vec<Entry<'a>>,
    keys: &'a [ForeignKey],
    pub(crate) catalog: &'a Catalog,
    /// How rows point at those that this class deletes.
    pub(crate) links: Vec<Link<'a>>,
}

/// Rows of `from` point at rows of `to`.
pub(crate) struct Link<'a> {
    pub from: &'a str,
    pub columns: Vec<&'a str>,
    pub to: &'a str,
    pub targets: Vec<&'a str>,
    /// The entries whose rows go with the one they point at. Any other row only keeps
    /// that one, unless it goes anyway.
    hung: Vec<usize>,
}

/// Does a row that points at `to` by these columns go with it? Only one key can say so:
/// the one it leads by, or else its only key to the class it goes with.
pub(crate) fn hangs_on(
    entries: &[Entry<'_>],
    keys: &[ForeignKey],
    entry: &Entry<'_>,
    columns: &[&str],
    to: &str,
) -> bool {
    let Some(class) = entry.class.filter(|_| entry.table.owns_rows) else {
        return false;
    };
    let is_in = |table: &str, class: &str| {
        { entries.iter() }.any(|e| e.table.name == table && e.owns(class))
    };
    let parent = match class.limit {
        Limit::WithRow(name) => Some(name),
        _ => None,
    };
    if let LeadsTo::Row { key, table } = entry.table.leads_to {
        if is_in(table, class.name) || parent.is_some_and(|name| is_in(table, name)) {
            return table == to && columns.contains(&key);
        }
    }
    let may_lose = |fk: &ForeignKey| {
        let mut columns = fk.columns.iter().filter_map(|name| entry.column(name));
        columns.any(|column| column.kind == Kind::MayLose)
    };
    let mut into = keys.iter().filter(|fk| {
        fk.table_name == entry.table.name
            && parent.is_some_and(|name| is_in(&fk.target, name))
            && !may_lose(fk)
    });
    match (into.next(), into.next()) {
        (Some(only), None) => only.target == to && only.columns == columns,
        _ => false,
    }
}

/// Which column of `target` a key points at. With no foreign key, its `id`.
pub(crate) fn target_of<'k>(
    keys: &'k [ForeignKey],
    table: &str,
    key: &str,
    target: &str,
) -> &'k str {
    keys.iter()
        .filter(|fk| fk.table_name == table && fk.target == target)
        .find_map(|fk| {
            let place = fk.columns.iter().position(|column| column == key)?;
            fk.target_columns.get(place)
        })
        .map_or("id", String::as_str)
}

pub(crate) fn quote(name: &str) -> String {
    let parts = name.split('.').map(|part| part.replace('"', "\"\""));
    let parts: Vec<_> = parts.map(|part| format!("\"{part}\"")).collect();
    parts.join(".")
}

pub(crate) fn list(alias: &str, columns: &[&str]) -> String {
    let columns = columns.iter().map(|c| format!("{alias}.{}", quote(c)));
    columns.collect::<Vec<_>>().join(", ")
}

pub(crate) fn condition(table: &Table) -> &str {
    table.condition.unwrap_or("TRUE")
}

/// The same where two tables are read, so that no column name means both.
fn condition_on(table: &Table, alias: &str) -> String {
    match table.condition {
        Some(condition) => on_row(condition, alias),
        None => "TRUE".to_owned(),
    }
}

fn on_row(condition: &str, alias: &str) -> String {
    format!("(SELECT {condition} FROM (SELECT {alias}.*) AS it)")
}

impl<'a> Rows<'a> {
    pub fn new(register: &'a Register, catalog: &'a Catalog, class: &'a Class) -> Self {
        let mut rows = Self {
            class,
            entries: register.entries(),
            keys: &catalog.foreign_keys,
            catalog,
            links: Vec::new(),
        };
        rows.links = rows.find_links();
        rows
    }

    fn find_links(&self) -> Vec<Link<'a>> {
        let mut links: Vec<Link<'a>> = Vec::new();
        let ours = { self.entries.iter() }
            .filter(|e| self.goes_along(e) || e.owns(self.class.name))
            .map(|e| e.table.name);
        for to in ours.collect::<BTreeSet<_>>() {
            let hung = |from: &str, columns: &[&str]| -> Vec<usize> {
                let hangs = |e: &Entry<'a>| {
                    e.table.name == from
                        && self.goes_along(e)
                        && hangs_on(&self.entries, self.keys, e, columns, to)
                };
                let entries = self.entries.iter().enumerate();
                entries.filter(|(_, e)| hangs(e)).map(|(n, _)| n).collect()
            };
            for fk in self.keys.iter().filter(|fk| fk.target == to) {
                let columns: Vec<_> = fk.columns.iter().map(String::as_str).collect();
                let hung = hung(&fk.table_name, &columns);
                // Postgres empties any other key, which the check has allowed.
                if !hung.is_empty() || matches!(fk.on_delete.as_str(), "a" | "r" | "c") {
                    let targets = fk.target_columns.iter().map(String::as_str).collect();
                    let from = &fk.table_name;
                    links.push(Link {
                        from,
                        columns,
                        to,
                        targets,
                        hung,
                    });
                }
            }
            for entry in self.entries.iter().filter(|e| self.goes_along(e)) {
                let LeadsTo::Row { key, table } = entry.table.leads_to else {
                    continue;
                };
                let from = entry.table.name;
                let known = |link: &Link<'_>| {
                    link.from == from && link.to == to && link.columns.contains(&key)
                };
                // There may be no foreign key.
                let hung = hung(from, &[key]);
                if table == to && !hung.is_empty() && !links.iter().any(known) {
                    let (columns, targets) = (vec![key], vec!["id"]);
                    links.push(Link {
                        from,
                        columns,
                        to,
                        targets,
                        hung,
                    });
                }
            }
        }
        links
    }

    pub(crate) fn own(&self) -> impl Iterator<Item = &Entry<'a>> {
        self.entries.iter().filter(|e| e.is_class(self.class.name))
    }

    /// Tables whose rows go by their own date.
    pub(crate) fn dated(&self) -> impl Iterator<Item = (&Entry<'a>, &'static str)> {
        self.own()
            .filter(|entry| entry.table.owns_rows && !entry.table.untimed)
            .filter_map(|entry| Some((entry, entry.table.counts_from?)))
    }

    /// The exact rule, with all that goes with a row, to tell whether a run was for
    /// this one.
    pub fn rule(&self, own_code: bool) -> String {
        let mut rule = match self.class.limit {
            Limit::After(period) => format!("{period:?}"),
            other => format!("{other:?}"),
        };
        for (entry, date) in self.dated() {
            let table = entry.table;
            rule += &format!("; {}.{date} where {}", table.name, condition(table));
        }
        let hung = self
            .links
            .iter()
            .filter(|link| !link.hung.is_empty())
            .map(|link| {
                format!(
                    "; {} goes with {} by {}",
                    link.from,
                    link.to,
                    link.columns.join(", ")
                )
            });
        let along = { self.entries.iter().filter(|e| self.goes_along(e)) }
            .map(|e| format!("; {} where {}", e.table.name, condition(e.table)));
        // Sorted, so listing them in another order is no change.
        rule.extend(hung.chain(along).collect::<BTreeSet<_>>());
        if own_code {
            rule += "; by own code";
        }
        rule
    }

    /// The ID of the person a row leads to, as text. Null, or no UUID, is nobody.
    fn person(&self, table: &Table, alias: &str) -> String {
        self.person_from(table, alias, &mut vec![table.name])
    }

    /// Everyone a row names, as a SQL list. One who is null, or no UUID, is nobody.
    fn people(&self, table: &Table, alias: &str) -> String {
        let first = self.person(table, alias);
        match table.also {
            Some(also) => format!(
                "ARRAY[{first}, CASE WHEN {} THEN lower({alias}.{}::text) END]",
                on_row(also.when, alias),
                quote(also.person),
            ),
            None => format!("ARRAY[{first}]"),
        }
    }

    fn person_from(&self, table: &Table, alias: &str, path: &mut Vec<&'a str>) -> String {
        match table.leads_to {
            LeadsTo::Person(column) | LeadsTo::PersonOrAddress { person: column, .. } => {
                format!("lower({alias}.{}::text)", quote(column))
            }
            // A row that leads round in a circle leads to nobody.
            LeadsTo::Row { key, table: next } if !path.contains(&next) => {
                let up = format!("p{}", path.len());
                path.push(next);
                let owners = { self.entries.iter() }
                    .filter(|e| e.table.owns_rows && e.table.name == next)
                    .map(|e| {
                        let person = self.person_from(e.table, &up, path);
                        format!("WHEN {} THEN {person}", condition(e.table))
                    });
                let owners = owners.collect::<Vec<_>>().join(" ");
                path.pop();
                if owners.is_empty() {
                    return "NULL::text".to_owned();
                }
                format!(
                    "(SELECT CASE {owners} END FROM {} {up} WHERE {up}.{} = {alias}.{})",
                    quote(next),
                    quote(target_of(self.keys, table.name, key, next)),
                    quote(key),
                )
            }
            _ => "NULL::text".to_owned(),
        }
    }

    /// Is the row kept, for whoever owns it or for a product's own columns on it?
    pub(crate) fn is_held(&self, table: &Table, alias: &str, held: &Held) -> String {
        let people = match held {
            Held::Everyone => return "TRUE".to_owned(),
            Held::People(people) if people.is_empty() => return "FALSE".to_owned(),
            Held::People(people) => people.iter().map(Uuid::to_string).collect::<Vec<_>>(),
        };
        let people = people.join(",");
        let columns_on_it = { self.entries.iter() }
            .filter(|e| e.class.is_some_and(|class| class.hold == CanHold::Yes))
            .map(|entry| entry.table)
            .filter(|other| !other.owns_rows && other.name == table.name);
        let kept = std::iter::once(table).chain(columns_on_it).map(|table| {
            format!(
                "(SELECT count(*) = 0 OR bool_or(person = ANY ('{{{people}}}'::text[]))
                  FROM unnest({}) AS leads (person) WHERE person ~ {UUID})",
                self.people(table, alias)
            )
        });
        format!("({})", kept.collect::<Vec<_>>().join(" OR "))
    }

    /// Does this class go when a row of the one being deleted goes?
    fn goes_with(&self, mut class: &'a Class) -> bool {
        for _ in 0..=self.entries.len() {
            let Limit::WithRow(name) = class.limit else {
                return false;
            };
            if name == self.class.name {
                return true;
            }
            let next = self.entries.iter().filter_map(|entry| entry.class);
            let Some(next) = { next }.find(|next| next.name == name) else {
                return false;
            };
            class = next;
        }
        false
    }

    /// Do these rows go only because another does? They have no date of their own, or
    /// are in a class that goes with this one.
    fn goes_along(&self, entry: &Entry<'a>) -> bool {
        let Some(class) = entry.class.filter(|_| entry.table.owns_rows) else {
            return false;
        };
        let undated = entry.table.counts_from.is_none() && !entry.table.untimed;
        (class.name == self.class.name && undated) || self.goes_with(class)
    }

    /// Whether a row goes with the one this link points at, and whether it is due itself.
    /// Neither if it is held.
    pub(crate) fn judge(&self, link: &Link<'a>, alias: &str, held: &Held) -> (String, String) {
        let any = |tests: Vec<String>| match tests.is_empty() {
            true => "FALSE".to_owned(),
            false => format!("coalesce({}, FALSE)", tests.join(" OR ")),
        };
        let test = |entry: &Entry<'a>| {
            let held = self.is_held(entry.table, alias, held);
            format!("({} AND NOT {held})", condition_on(entry.table, alias))
        };
        let along = link.hung.iter().map(|n| test(&self.entries[*n]));
        let due = { self.dated() }
            .filter(|(e, _)| e.table.name == link.from)
            .map(|(e, date)| format!("({} AND {alias}.{} < $1)", test(e), quote(date)));
        (any(along.collect()), any(due.collect()))
    }

    /// Views of this class and of those that go with it, as listed: one may read another.
    pub fn views(&self) -> Vec<&'static str> {
        let mut views = Vec::new();
        for class in self.entries.iter().filter_map(|entry| entry.class) {
            if class.name == self.class.name || self.goes_with(class) {
                let new = class.views.iter().filter(|view| !views.contains(*view));
                views.extend(new.copied().collect::<Vec<_>>());
            }
        }
        views
    }

    /// All the class's rows, those of `person`, and those that name nobody.
    pub async fn whose(
        &self,
        conn: &mut PgConnection,
        person: Option<Uuid>,
    ) -> Result<(i64, i64, i64), sqlx::Error> {
        let mut sum = (0, 0, 0);
        for entry in self.own() {
            let sql = format!(
                "SELECT count(*), count(*) FILTER (WHERE $1 = ANY (people)),
                     count(*) FILTER (WHERE NOT EXISTS (
                         SELECT FROM unnest(people) AS person WHERE person ~ {UUID}))
                 FROM (SELECT {} AS people FROM {} t WHERE {}) AS leads",
                self.people(entry.table, "t"),
                quote(entry.table.name),
                condition(entry.table),
            );
            let (all, theirs, nameless): (i64, i64, i64) = sqlx::query_as(AssertSqlSafe(sql))
                .bind(person.map(|person| person.to_string()))
                .fetch_one(&mut *conn)
                .await?;
            sum = (sum.0 + all, sum.1 + theirs, sum.2 + nameless);
        }
        Ok(sum)
    }

    /// Rows that go with another are part of that one, and not counted.
    pub async fn count_old(
        &self,
        conn: &mut PgConnection,
        cutoff: chrono::DateTime<chrono::Utc>,
        held: &Held,
    ) -> Result<OldRows, sqlx::Error> {
        let mut sum = OldRows::default();
        for (entry, date) in self.dated() {
            let blocked = self.count_blocked(conn, entry, date, cutoff, held).await?;
            sum.blocked += blocked;
            let date = format!("t.{}", quote(date));
            let sql = format!(
                "SELECT count(*), count(*) FILTER (WHERE due), count(*) FILTER (WHERE due AND held),
                     count(*) FILTER (WHERE due IS NULL)
                 FROM (SELECT {date} < $1 AS due, CASE WHEN {date} < $1 THEN {} END AS held
                     FROM {} t WHERE {}) AS judged",
                self.is_held(entry.table, "t", held),
                quote(entry.table.name),
                condition(entry.table),
            );
            let (total, found, kept, undated): (i64, i64, i64, i64) =
                sqlx::query_as(AssertSqlSafe(sql))
                    .bind(cutoff)
                    .fetch_one(&mut *conn)
                    .await?;
            sum.total += total;
            sum.found += found;
            sum.held += kept;
            sum.undated += undated;
        }
        for entry in self.own().filter(|entry| entry.table.untimed) {
            let table = quote(entry.table.name);
            let condition = condition(entry.table);
            let sql = format!("SELECT count(*) FROM {table} t WHERE {condition}");
            let total: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
                .fetch_one(&mut *conn)
                .await?;
            sum.total += total;
        }
        Ok(sum)
    }
}
