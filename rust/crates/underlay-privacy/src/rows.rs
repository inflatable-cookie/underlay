//! The SQL that finds, counts and deletes one class's rows, made from the register.
//!
//! Every name comes from the register, and is quoted. Nothing a row holds is ever put
//! into the text.

use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use crate::catalog::{Catalog, ForeignKey};
use crate::class::{Class, Column, Kind, LeadsTo, Limit, Table};
use crate::error::PrivacyResult;
use crate::files::drop_files;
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
    class: &'a Class,
    entries: Vec<Entry<'a>>,
    keys: &'a [ForeignKey],
}

/// A row that goes with the row it hangs on.
struct Child<'r> {
    entry: &'r Entry<'r>,
    columns: Vec<&'r str>,
    target_columns: Vec<&'r str>,
}

/// One table's part of a delete, which gives back the storage keys of what went.
struct Delete {
    sql: String,
    stores: Vec<&'static str>,
}

pub(crate) fn quote(name: &str) -> String {
    let parts = name.split('.').map(|part| part.replace('"', "\"\""));
    let parts: Vec<_> = parts.map(|part| format!("\"{part}\"")).collect();
    parts.join(".")
}

fn list(alias: &str, columns: &[&str]) -> String {
    let columns = columns.iter().map(|c| format!("{alias}.{}", quote(c)));
    columns.collect::<Vec<_>>().join(", ")
}

fn condition(table: &Table) -> &str {
    table.condition.unwrap_or("TRUE")
}

impl<'a> Rows<'a> {
    pub fn new(register: &'a Register, catalog: &'a Catalog, class: &'a Class) -> Self {
        Self {
            class,
            entries: register.entries(),
            keys: &catalog.foreign_keys,
        }
    }

    fn own(&self) -> impl Iterator<Item = &Entry<'a>> {
        self.entries.iter().filter(|e| e.is_class(self.class.name))
    }

    /// Tables whose rows go by their own date.
    fn dated(&self) -> impl Iterator<Item = (&Entry<'a>, &'static str)> {
        self.own()
            .filter(|entry| entry.table.owns_rows && !entry.table.untimed)
            .filter_map(|entry| Some((entry, entry.table.counts_from?)))
    }

    /// The exact rule, to tell whether a run was for this one.
    pub fn rule(&self) -> String {
        let limit = match self.class.limit {
            Limit::After(period) => format!("{period:?}"),
            other => format!("{other:?}"),
        };
        self.dated().fold(limit, |rule, (entry, date)| {
            let table = entry.table;
            format!("{rule}; {}.{date} where {}", table.name, condition(table))
        })
    }

    /// The ID of the person a row leads to, as text. Null, or no UUID, is nobody.
    fn person(&self, table: &Table, alias: &str, depth: usize) -> String {
        match table.leads_to {
            LeadsTo::Person(column) | LeadsTo::PersonOrAddress { person: column, .. } => {
                format!("lower({alias}.{}::text)", quote(column))
            }
            LeadsTo::Row { key, table: next } if depth <= self.entries.len() => {
                let Some(parent) = self.entries.iter().find(|e| e.table.name == next) else {
                    return "NULL::text".to_owned();
                };
                let up = format!("p{depth}");
                format!(
                    "(SELECT {} FROM {} {up} WHERE {up}.{} = {alias}.{})",
                    self.person(parent.table, &up, depth + 1),
                    quote(next),
                    quote(self.target_of(table.name, key, next)),
                    quote(key),
                )
            }
            _ => "NULL::text".to_owned(),
        }
    }

    /// Which column of `target` a key points at. With no foreign key, its `id`.
    fn target_of(&self, table: &str, key: &str, target: &str) -> &str {
        self.keys
            .iter()
            .filter(|fk| fk.table_name == table && fk.target == target)
            .find_map(|fk| {
                let place = fk.columns.iter().position(|column| column == key)?;
                fk.target_columns.get(place)
            })
            .map_or("id", String::as_str)
    }

    fn is_held(&self, table: &Table, alias: &str, held: &Held) -> String {
        match held {
            Held::Everyone => "TRUE".to_owned(),
            Held::People(people) if people.is_empty() => "FALSE".to_owned(),
            Held::People(people) => {
                let people: Vec<_> = people.iter().map(Uuid::to_string).collect();
                format!(
                    "(SELECT person IS NULL OR person !~ {UUID}
                          OR person = ANY ('{{{}}}'::text[])
                      FROM (SELECT {} AS person) AS leads)",
                    people.join(","),
                    self.person(table, alias, 0)
                )
            }
        }
    }

    /// Tables whose rows go with a row of `table`: they have no date of their own, or
    /// are in a class that goes with this one.
    fn children<'r>(&'r self, table: &'r Table) -> Vec<Child<'r>> {
        let mut children = Vec::new();
        for entry in &self.entries {
            let Some(class) = entry.class.filter(|_| entry.table.owns_rows) else {
                continue;
            };
            let hangs_by = match entry.table.leads_to {
                LeadsTo::Row { key, table: on } if on == table.name => Some(key),
                _ => None,
            };
            let same = class.name == self.class.name
                && entry.table.counts_from.is_none()
                && !entry.table.untimed;
            let with = matches!(class.limit, Limit::WithRow(name) if name == self.class.name);
            let may_lose = |fk: &ForeignKey| {
                let mut columns = fk.columns.iter().filter_map(|name| entry.column(name));
                columns.any(|column: &Column| column.kind == Kind::MayLose)
            };
            let keys = self.keys.iter().filter(|fk| {
                fk.table_name == entry.table.name
                    && fk.target == table.name
                    && match hangs_by {
                        Some(key) => fk.columns.iter().any(|column| column == key),
                        None => with && !may_lose(fk),
                    }
            });
            if !same && !with {
                continue;
            }
            let before = children.len();
            children.extend(keys.map(|fk| Child {
                entry,
                columns: fk.columns.iter().map(String::as_str).collect(),
                target_columns: fk.target_columns.iter().map(String::as_str).collect(),
            }));
            if let (true, Some(key)) = (children.len() == before, hangs_by) {
                children.push(Child {
                    entry,
                    columns: vec![key],
                    target_columns: vec!["id"],
                });
            }
        }
        children
    }

    /// Is there a row that needs this one, and does not go with it? `due` leaves out
    /// rows that this same run will delete, for a count made before it starts.
    fn is_blocked(&self, table: &Table, alias: &str, depth: usize, due: Option<&Held>) -> String {
        let mut any = Vec::new();
        let children = if depth <= self.entries.len() {
            self.children(table)
        } else {
            Vec::new()
        };
        let below = format!("b{depth}");
        let points = |columns: &[&str], target_columns: &[&str]| {
            format!(
                "({}) = ({})",
                list(&below, columns),
                list(alias, target_columns)
            )
        };
        for fk in self.keys.iter().filter(|fk| fk.target == table.name) {
            // Postgres empties the others, which the check has allowed.
            if !matches!(fk.on_delete.as_str(), "a" | "r" | "c") {
                continue;
            }
            let columns: Vec<_> = fk.columns.iter().map(String::as_str).collect();
            let targets: Vec<_> = fk.target_columns.iter().map(String::as_str).collect();
            let goes_too = children
                .iter()
                .filter(|child| child.entry.table.name == fk.table_name && child.columns == columns)
                .map(|child| {
                    let blocked = self.is_blocked(child.entry.table, &below, depth + 1, due);
                    format!("(({}) AND NOT {blocked})", condition(child.entry.table))
                });
            let due_too = self
                .dated()
                .filter(|(entry, _)| due.is_some() && entry.table.name == fk.table_name)
                .map(|(entry, date)| {
                    let held = self.is_held(entry.table, &below, due.expect("filtered above"));
                    let date = quote(date);
                    let condition = condition(entry.table);
                    format!("(({condition}) AND {below}.{date} < $1 AND NOT {held})")
                });
            let fine: Vec<_> = goes_too.chain(due_too).collect();
            let fine = if fine.is_empty() {
                "FALSE".to_owned()
            } else {
                fine.join(" OR ")
            };
            any.push(format!(
                "EXISTS (SELECT FROM {} {below} WHERE {} AND ({fine}) IS NOT TRUE)",
                quote(&fk.table_name),
                points(&columns, &targets),
            ));
        }
        if any.is_empty() {
            "FALSE".to_owned()
        } else {
            format!("({})", any.join(" OR "))
        }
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
                "SELECT count(*), count(*) FILTER (WHERE person = $1),
                     count(*) FILTER (WHERE person IS NULL OR person !~ {UUID})
                 FROM (SELECT {} AS person FROM {} t WHERE {}) AS leads",
                self.person(entry.table, "t", 0),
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
            let date = format!("t.{}", quote(date));
            let sql = format!(
                "SELECT count(*), count(*) FILTER (WHERE due), count(*) FILTER (WHERE due AND held),
                     count(*) FILTER (WHERE due AND NOT held AND blocked),
                     count(*) FILTER (WHERE due IS NULL)
                 FROM (SELECT {date} < $1 AS due,
                         CASE WHEN {date} < $1 THEN {} END AS held,
                         CASE WHEN {date} < $1 THEN {} END AS blocked
                     FROM {} t WHERE {}) AS judged",
                self.is_held(entry.table, "t", held),
                self.is_blocked(entry.table, "t", 0, Some(held)),
                quote(entry.table.name),
                condition(entry.table),
            );
            let (total, found, held, blocked, undated): (i64, i64, i64, i64, i64) =
                sqlx::query_as(AssertSqlSafe(sql))
                    .bind(cutoff)
                    .fetch_one(&mut *conn)
                    .await?;
            sum.total += total;
            sum.found += found;
            sum.held += held;
            sum.blocked += blocked;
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

    /// Delete up to `at_most` old rows that are not held or needed, with those that go
    /// with them. Leaves rows someone else has locked for next time.
    pub async fn delete_old(
        &self,
        conn: &mut PgConnection,
        cutoff: chrono::DateTime<chrono::Utc>,
        held: &Held,
        at_most: i64,
    ) -> PrivacyResult<i64> {
        let mut left = at_most;
        for (entry, date) in self.dated() {
            if left == 0 {
                break;
            }
            left -= self
                .delete_from(conn, entry, date, cutoff, held, left)
                .await?;
        }
        Ok(at_most - left)
    }

    async fn delete_from(
        &self,
        conn: &mut PgConnection,
        entry: &Entry<'a>,
        date: &str,
        cutoff: chrono::DateTime<chrono::Utc>,
        held: &Held,
        at_most: i64,
    ) -> PrivacyResult<i64> {
        let table = quote(entry.table.name);
        let date = format!("t0.{}", quote(date));
        // Two partitions can use the same `ctid`.
        let place = "t0.tableoid::bigint::text || t0.ctid::text";
        let find = format!(
            "SELECT t0.ctid::text, {place} FROM {table} t0
             WHERE ({}) AND {date} < $1 AND NOT {} AND NOT {}",
            condition(entry.table),
            self.is_held(entry.table, "t0", held),
            self.is_blocked(entry.table, "t0", 0, None),
        );
        let lock = format!("{find} ORDER BY {date} LIMIT $2 FOR UPDATE OF t0 SKIP LOCKED");
        let (ctids, places): (Vec<String>, Vec<String>) = sqlx::query_as(AssertSqlSafe(lock))
            .bind(cutoff)
            .bind(at_most)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .unzip();
        // Look again now they are locked: a row that needs one may have been saved
        // while they were being found. From here none can be.
        let again = format!("{find} AND t0.ctid = ANY ($2::text[]::tid[]) AND {place} = ANY ($3)");
        let (ctids, places): (Vec<String>, Vec<String>) = sqlx::query_as(AssertSqlSafe(again))
            .bind(cutoff)
            .bind(ctids)
            .bind(places)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .unzip();
        if ctids.is_empty() {
            return Ok(0);
        }

        let mut deletes = Vec::new();
        let these = format!("t0.ctid = ANY ($1::text[]::tid[]) AND {place} = ANY ($2)");
        self.plan(entry, 0, &these, &mut deletes);
        let mut files = Vec::new();
        let mut deleted = 0;
        for delete in deletes {
            // From the rows as they went, so a file named a moment ago is not lost.
            let keys: Vec<Vec<Option<String>>> = sqlx::query_scalar(AssertSqlSafe(delete.sql))
                .bind(&ctids)
                .bind(&places)
                .fetch_all(&mut *conn)
                .await?;
            // The last one is the table itself.
            deleted = keys.len();
            for (store, key) in keys
                .into_iter()
                .flat_map(|row| delete.stores.iter().zip(row))
            {
                files.extend(key.map(|key| ((*store).to_owned(), key)));
            }
        }
        drop_files(conn, files).await?;
        Ok(i64::try_from(deleted).unwrap_or(i64::MAX))
    }

    fn plan(&self, entry: &Entry<'_>, depth: usize, these: &str, deletes: &mut Vec<Delete>) {
        let alias = format!("t{depth}");
        let table = quote(entry.table.name);
        if depth <= self.entries.len() {
            for child in self.children(entry.table) {
                let below = format!("t{}", depth + 1);
                let under = format!(
                    "({}) AND ({}) IN (SELECT {} FROM {table} {alias} WHERE {these})",
                    condition(child.entry.table),
                    list(&below, &child.columns),
                    list(&alias, &child.target_columns),
                );
                self.plan(child.entry, depth + 1, &under, deletes);
            }
        }
        let files = entry
            .columns
            .iter()
            .filter_map(|(_, column)| match column.kind {
                Kind::File { store } => {
                    Some((store, format!("{alias}.{}::text", quote(column.name))))
                }
                _ => None,
            });
        let (stores, keys): (Vec<_>, Vec<_>) = files.unzip();
        let keys = keys.join(", ");
        deletes.push(Delete {
            sql: format!(
                "DELETE FROM {table} {alias} WHERE {these} RETURNING ARRAY[{keys}]::text[]"
            ),
            stores,
        });
    }
}
