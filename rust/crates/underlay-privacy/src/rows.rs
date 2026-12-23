//! The SQL that finds, counts and deletes one class's rows, made from the register.
//!
//! Every name comes from the register, and is quoted. Nothing a row holds is ever put
//! into the text.

use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use crate::catalog::{Catalog, ForeignKey};
use crate::class::{CanHold, Class, Column, Kind, LeadsTo, Limit, Table};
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
            self.add_children(table, 0, &mut rule);
        }
        if own_code {
            rule += "; by own code";
        }
        rule
    }

    fn add_children(&self, table: &Table, depth: usize, rule: &mut String) {
        for child in self
            .children(table)
            .iter()
            .filter(|_| depth <= self.entries.len())
        {
            let below = child.entry.table;
            let by = child.columns.join(", ");
            *rule += &format!("; with {} by {by} where {}", below.name, condition(below));
            self.add_children(below, depth + 1, rule);
        }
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

    /// Is the row kept, for whoever owns it or for a product's own columns on it?
    fn is_held(&self, table: &Table, alias: &str, held: &Held) -> String {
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
                "(SELECT person IS NULL OR person !~ {UUID}
                      OR person = ANY ('{{{people}}}'::text[])
                  FROM (SELECT {} AS person) AS leads)",
                self.person(table, alias, 0)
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
            let with = self.goes_with(class);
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

    /// Is there a row that points at this one, and may not go with it? One that is held
    /// may not. `counting` leaves out rows that this same run will delete, for a count
    /// made before it starts.
    fn is_blocked(
        &self,
        table: &Table,
        alias: &str,
        depth: usize,
        held: &Held,
        counting: bool,
    ) -> String {
        let children = if depth <= self.entries.len() {
            self.children(table)
        } else {
            Vec::new()
        };
        // Postgres empties other keys, which the check has allowed.
        let keys = { self.keys.iter() }
            .filter(|fk| {
                fk.target == table.name && matches!(fk.on_delete.as_str(), "a" | "r" | "c")
            })
            .map(|fk| {
                let columns = fk.columns.iter().map(String::as_str).collect();
                let targets = fk.target_columns.iter().map(String::as_str).collect();
                (fk.table_name.as_str(), columns, targets)
            });
        let mut points: Vec<(&str, Vec<&str>, Vec<&str>)> = keys.collect();
        // A row that goes along may have no key, or one that would only be emptied.
        for child in &children {
            let name = child.entry.table.name;
            if !points
                .iter()
                .any(|(table, by, _)| *table == name && *by == child.columns)
            {
                points.push((name, child.columns.clone(), child.target_columns.clone()));
            }
        }

        let below = format!("b{depth}");
        let any = points.iter().map(|(name, columns, targets)| {
            let goes_too = { children.iter() }
                .filter(|child| child.entry.table.name == *name && child.columns == *columns)
                .map(|child| {
                    let table = child.entry.table;
                    let blocked = self.is_blocked(table, &below, depth + 1, held, counting);
                    let held = self.is_held(table, &below, held);
                    format!("(({}) AND NOT {held} AND NOT {blocked})", condition(table))
                });
            let due_too = { self.dated() }
                .filter(|(entry, _)| counting && entry.table.name == *name)
                .map(|(entry, date)| {
                    let held = self.is_held(entry.table, &below, held);
                    let (date, condition) = (quote(date), condition(entry.table));
                    format!("(({condition}) AND {below}.{date} < $1 AND NOT {held})")
                });
            let fine: Vec<_> = goes_too.chain(due_too).collect();
            let fine = if fine.is_empty() {
                "FALSE".to_owned()
            } else {
                fine.join(" OR ")
            };
            format!(
                "EXISTS (SELECT FROM {} {below} WHERE ({}) = ({}) AND ({fine}) IS NOT TRUE)",
                quote(name),
                list(&below, columns),
                list(alias, targets),
            )
        });
        let any: Vec<_> = any.collect();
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
                self.is_blocked(entry.table, "t", 0, held, true),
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
            self.is_blocked(entry.table, "t0", 0, held, false),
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
        let on_it = |e: &&Entry<'_>| !e.table.owns_rows && e.table.name == entry.table.name;
        let columns = { self.entries.iter().filter(on_it) }.flat_map(|e| &e.columns);
        let files = { entry.columns.iter().chain(columns) }.filter_map(|(_, column)| match column
            .kind
        {
            Kind::File { store } => Some((store, format!("{alias}.{}::text", quote(column.name)))),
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
