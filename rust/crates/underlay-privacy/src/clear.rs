//! One person's rows of one class: counting them, and deleting or blanking them as the
//! register says.

use std::collections::BTreeMap;

use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use crate::catalog::FoundColumn;
use crate::class::{About, Column, Kind, LeadsTo, OnBlank, OnDelete, Table};
use crate::error::PrivacyResult;
use crate::holds::Held;
use crate::register::Entry;
use crate::requests::KnownAs;
use crate::rows::{condition, quote, Rows};
use crate::tree::{only, place, Gone};
use crate::whose::{Theirs, Whom, Whose, GIVEN};

/// A column that this crate clears, and how.
struct Cleared<'a> {
    column: &'a Column,
    /// What it becomes, as SQL.
    value: String,
    /// Which rows' columns to clear: those of the first person, the second or either.
    about: Option<About>,
}

impl<'a> Rows<'a> {
    fn finder(&self) -> Whose<'_> {
        Whose {
            entries: &self.entries,
            catalog: self.catalog,
        }
    }

    /// Who to look for in this class.
    pub(crate) async fn whom(
        &self,
        conn: &mut PgConnection,
        whose: (Uuid, Option<Uuid>),
        known_as: &[KnownAs],
    ) -> Result<Whom, sqlx::Error> {
        let tables: Vec<_> = self.own().map(|entry| entry.table).collect();
        self.finder().whom(conn, &tables, whose, known_as).await
    }

    async fn sum(
        conn: &mut PgConnection,
        whom: &Whom,
        entry: &Entry<'_>,
        test: &str,
    ) -> Result<i64, sqlx::Error> {
        let sql = format!(
            "WITH {GIVEN} SELECT count(*) FROM {} t WHERE ({}) AND {test}",
            quote(entry.table.name),
            condition(entry.table),
        );
        sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(&whom.person)
            .bind(&whom.known_as)
            .bind(whom.request)
            .fetch_one(conn)
            .await
    }

    /// Their rows in each table, whatever a deletion does with them.
    pub(crate) async fn count_theirs(
        &self,
        conn: &mut PgConnection,
        whom: &Whom,
    ) -> Result<BTreeMap<String, i64>, sqlx::Error> {
        let mut counts = BTreeMap::new();
        for entry in self.own() {
            let theirs = self.finder().theirs(entry.table, "t").either();
            let count = Self::sum(conn, whom, entry, &theirs).await?;
            if count > 0 {
                *counts.entry(entry.table.name.to_owned()).or_default() += count;
            }
        }
        Ok(counts)
    }

    /// Rows with their address that name nobody, and are not shown to be theirs.
    pub(crate) async fn count_nameless(
        &self,
        conn: &mut PgConnection,
        whom: &Whom,
    ) -> Result<i64, sqlx::Error> {
        let mut nameless = 0;
        for entry in self.own() {
            let LeadsTo::PersonOrAddress {
                person, address, ..
            } = entry.table.leads_to
            else {
                continue;
            };
            let test = format!(
                "t.{} IS NULL AND NOT {} AND EXISTS (
                     SELECT FROM jsonb_to_recordset($2::jsonb) AS known (kind text, value text)
                     WHERE {})",
                quote(person),
                self.finder().theirs(entry.table, "t").either(),
                self.finder().is_known(entry.table, address, "t"),
            );
            nameless += Self::sum(conn, whom, entry, &test).await?;
        }
        Ok(nameless)
    }

    /// Is any row of theirs kept by a hold, on them or on the other person it is about?
    /// Then the whole class waits.
    pub(crate) async fn any_held(
        &self,
        conn: &mut PgConnection,
        whom: &Whom,
        held: &Held,
    ) -> Result<bool, sqlx::Error> {
        if matches!(held, Held::People(people) if people.is_empty()) {
            return Ok(false);
        }
        for entry in self.own() {
            let test = format!(
                "{} AND {}",
                self.finder().theirs(entry.table, "t").either(),
                self.is_held(entry.table, "t", held),
            );
            if Self::sum(conn, whom, entry, &test).await? > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How many rows are still to be deleted or blanked.
    pub(crate) async fn count_left(
        &self,
        conn: &mut PgConnection,
        whom: &Whom,
    ) -> Result<i64, sqlx::Error> {
        let mut left = 0;
        for entry in self.own() {
            let theirs = self.finder().theirs(entry.table, "t");
            let test = match entry.on_delete() {
                Some(OnDelete::Delete) => theirs.either(),
                Some(OnDelete::Blank) => self.is_left(entry, &theirs, false),
                _ => continue,
            };
            left += Self::sum(conn, whom, entry, &test).await?;
        }
        Ok(left)
    }

    /// Every stored file that a deletion would stop their rows from naming.
    pub(crate) async fn files_of(
        &self,
        conn: &mut PgConnection,
        whom: &Whom,
    ) -> Result<Vec<(String, String)>, sqlx::Error> {
        let mut files = Vec::new();
        for entry in self.own() {
            let goes = entry.on_delete() == Some(OnDelete::Delete);
            // The columns of a class of its own on these rows are that class's.
            for (_, column) in &entry.columns {
                let Kind::File { store } = column.kind else {
                    continue;
                };
                let is_blanked =
                    matches!(column.on_blank, Some(OnBlank::Cleared | OnBlank::OwnCode))
                        && entry.on_delete() == Some(OnDelete::Blank);
                if !goes && !is_blanked {
                    continue;
                }
                let theirs = self.finder().theirs(entry.table, "t");
                let sql = format!(
                    "WITH {GIVEN} SELECT t.{0}::text FROM {1} t
                     WHERE ({2}) AND {3} AND t.{0} IS NOT NULL",
                    quote(column.name),
                    quote(entry.table.name),
                    condition(entry.table),
                    by(&theirs, whom_about(entry.table, column)),
                );
                let keys: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
                    .bind(&whom.person)
                    .bind(&whom.known_as)
                    .bind(whom.request)
                    .fetch_all(&mut *conn)
                    .await?;
                files.extend(keys.into_iter().map(|key| (store.to_owned(), key)));
            }
        }
        Ok(files)
    }

    /// Delete or blank all of it. The caller has asked whether a hold keeps any, and drops
    /// the files.
    /// `is_first` if nothing of theirs was cleared yet.
    pub(crate) async fn clear(
        &self,
        conn: &mut PgConnection,
        whom: &Whom,
        is_first: bool,
    ) -> PrivacyResult<Gone> {
        // A row is locked before those that hang on it are looked for, so nothing with a key
        // is added behind it. All are found before any is changed, because a blanked one
        // may no longer lead to them.
        let mut entries: Vec<_> = self.own().collect();
        entries.sort_by_key(|entry| self.depth(entry.table));
        let mut deletes: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let mut blanks = Vec::new();
        for entry in entries {
            let theirs = self.finder().theirs(entry.table, "t");
            let test = match entry.on_delete() {
                Some(OnDelete::Delete) => theirs.either(),
                Some(OnDelete::Blank) => self.is_left(entry, &theirs, is_first),
                _ => continue,
            };
            let second = theirs.second.as_deref().unwrap_or("FALSE");
            let sql = format!(
                "WITH {GIVEN} SELECT {}, {}, {second} FROM {} t WHERE ({}) AND {test} FOR UPDATE",
                place("t"),
                theirs.first,
                quote(entry.table.name),
                condition(entry.table),
            );
            let found: Vec<(String, bool, bool)> = sqlx::query_as(AssertSqlSafe(sql))
                .bind(&whom.person)
                .bind(&whom.known_as)
                .bind(whom.request)
                .fetch_all(&mut *conn)
                .await?;
            if found.is_empty() {
                continue;
            }
            if entry.on_delete() == Some(OnDelete::Delete) {
                let places = deletes.entry(entry.table.name).or_default();
                places.extend(found.into_iter().map(|(place, ..)| place));
            } else {
                blanks.push((entry, found));
            }
        }
        // First, because a blanked key may point at a row that goes.
        let mut all = Gone::default();
        for (entry, found) in blanks {
            self.blank(conn, entry, found, &mut all).await?;
        }
        let gone = self.delete(conn, &deletes).await?;
        for (table, rows) in gone.rows {
            *all.rows.entry(table).or_default() += rows;
        }
        all.files.extend(gone.files);
        Ok(all)
    }

    async fn blank(
        &self,
        conn: &mut PgConnection,
        entry: &Entry<'a>,
        found: Vec<(String, bool, bool)>,
        all: &mut Gone,
    ) -> Result<(), sqlx::Error> {
        let (mut set, mut stores, mut keys) = (Vec::new(), Vec::new(), Vec::new());
        for Cleared {
            column,
            value,
            about,
        } in self.cleared(entry)
        {
            let name = quote(column.name);
            let when = match about {
                Some(About::First) => "g.is_first",
                Some(About::Second) => "g.is_second",
                None => "TRUE",
            };
            set.push(format!(
                "{name} = CASE WHEN {when} THEN {value} ELSE t.{name} END"
            ));
            if let Kind::File { store } = column.kind {
                stores.push(store);
                keys.push(format!("CASE WHEN {when} THEN before.{name}::text END"));
            }
        }
        if set.is_empty() {
            return Ok(());
        }
        // The row as it was is read beside it, because only that names the file.
        let sql = format!(
            "UPDATE {table} t SET {} FROM {table} before,
                 unnest($1::text[], $2::boolean[], $3::boolean[]) AS g (place, is_first, is_second)
             WHERE {} = g.place AND {} AND before.tableoid = t.tableoid AND before.ctid = t.ctid
             RETURNING ARRAY[{}]::text[]",
            set.join(", "),
            place("t"),
            only("t", 1),
            keys.join(", "),
            table = quote(entry.table.name),
        );
        let (places, rest): (Vec<_>, Vec<_>) = { found.into_iter() }
            .map(|(place, a, b)| (place, (a, b)))
            .unzip();
        let (first, second): (Vec<bool>, Vec<bool>) = rest.into_iter().unzip();
        let changed: Vec<Vec<Option<String>>> = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(places)
            .bind(first)
            .bind(second)
            .fetch_all(conn)
            .await?;
        *all.rows.entry(entry.table.name.to_owned()).or_default() +=
            i64::try_from(changed.len()).unwrap_or(i64::MAX);
        for keys in changed {
            for (store, key) in stores.iter().zip(keys) {
                all.files.extend(key.map(|key| ((*store).to_owned(), key)));
            }
        }
        Ok(())
    }

    /// How many rows it hangs on, one on the next.
    fn depth(&self, table: &Table) -> usize {
        let mut depth = 0;
        let mut leads_to = table.leads_to;
        while let LeadsTo::Row { table: next, .. } = leads_to {
            depth += 1;
            let mut owners = self.entries.iter().map(|entry| entry.table);
            match owners.find(|owner| owner.owns_rows && owner.name == next) {
                Some(owner) if depth <= self.entries.len() => leads_to = owner.leads_to,
                _ => break,
            }
        }
        depth
    }

    /// Is something on this row still to be cleared? A value that is new each time, such as
    /// a random one, looks the same before and after, so only the first time counts it.
    fn is_left(&self, entry: &Entry<'a>, theirs: &Theirs, is_first: bool) -> String {
        let mut tests = Vec::new();
        for cleared in self.cleared(entry) {
            let name = quote(cleared.column.name);
            let table = entry.table.name;
            let found = self.catalog.column(table, cleared.column.name);
            let is_fixed = found.is_none_or(|found| found.nullable || !found.default_changes);
            let is_json = found.is_some_and(|found| found.type_name == "json");
            // Postgres cannot compare two values of plain `json`.
            let cast = if is_json { "::jsonb" } else { "" };
            if is_fixed {
                tests.push(format!(
                    "({} AND t.{name}{cast} IS DISTINCT FROM ({}){cast})",
                    by(theirs, cleared.about),
                    cleared.value
                ));
            } else if is_first {
                tests.push(by(theirs, cleared.about));
            }
        }
        // Where its own code takes the person off a row, one that still names them is left.
        let first = person_column(entry.table);
        let own_code = { entry.columns.iter() }
            .filter(|(_, column)| column.on_blank == Some(OnBlank::OwnCode))
            .filter_map(|(_, column)| {
                let is_first = Some(column.name) == first;
                let is_second = entry
                    .table
                    .also
                    .is_some_and(|also| also.person == column.name);
                match (is_first, is_second) {
                    (true, _) => Some(theirs.first.clone()),
                    (_, true) => theirs.second.clone(),
                    _ => None,
                }
            });
        tests.extend(own_code);
        if entry.table.name == "auth.users" && entry.table.owns_rows {
            let shell = "t.email <> 'deleted-' || t.id || '@deleted.invalid'";
            tests.push(format!("({} AND {shell})", theirs.first));
        }
        match tests.is_empty() {
            true => "FALSE".to_owned(),
            false => format!("({})", tests.join(" OR ")),
        }
    }

    fn cleared<'e>(&self, entry: &'e Entry<'a>) -> Vec<Cleared<'e>> {
        { entry.columns.iter() }
            .filter(|(_, column)| column.on_blank == Some(OnBlank::Cleared))
            .map(|(_, column)| Cleared {
                column,
                value: cleared_value(column, self.catalog.column(entry.table.name, column.name)),
                about: whom_about(entry.table, column),
            })
            .collect()
    }
}

fn person_column(table: &Table) -> Option<&'static str> {
    match table.leads_to {
        LeadsTo::Person(column) | LeadsTo::PersonOrAddress { person: column, .. } => Some(column),
        _ => None,
    }
}

/// Which of the two people a column is about, on a table that has two. One by which the row
/// leads to a person is about them. Any other that does not say goes with either.
pub(crate) fn whom_about(table: &Table, column: &Column) -> Option<About> {
    let also = table.also?;
    if also.person == column.name {
        Some(About::Second)
    } else if table.leads_to.columns().contains(&column.name) {
        Some(About::First)
    } else {
        column.about
    }
}

fn by(theirs: &Theirs, about: Option<About>) -> String {
    match (about, &theirs.second) {
        (Some(About::First), _) => theirs.first.clone(),
        (Some(About::Second), Some(second)) => second.clone(),
        _ => theirs.either(),
    }
}

/// Null, or else its default. JSON keeps its `Plain` keys, except where one holds an object,
/// whose own keys nobody has listed.
fn cleared_value(column: &Column, found: Option<&FoundColumn>) -> String {
    let nullable = found.is_none_or(|found| found.nullable);
    let default = found.and_then(|found| found.default_sql.clone());
    let empty = match default {
        Some(default) if !nullable => format!("({default})"),
        _ => "NULL".to_owned(),
    };
    let Kind::Json(keys) = &column.kind else {
        return empty;
    };
    let plain: Vec<String> = { keys.iter() }
        .filter(|(_, kind)| *kind == Kind::Plain)
        .map(|(key, _)| format!("'{}'", key.replace('\'', "''")))
        .collect();
    let Some(found) = found.filter(|_| !plain.is_empty()) else {
        return empty;
    };
    let name = format!("t.{}::jsonb", quote(column.name));
    let kept = |object: &str| {
        format!(
            "(SELECT coalesce(jsonb_object_agg(key, value), '{{}}') FROM jsonb_each({object})
              WHERE key = ANY (ARRAY[{}])
                  AND NOT jsonb_path_exists(value, '$.** ? (@.type() == \"object\")'))",
            plain.join(", ")
        )
    };
    format!(
        "coalesce((CASE jsonb_typeof({name}) WHEN 'object' THEN {}
             WHEN 'array' THEN (SELECT coalesce(jsonb_agg({} ORDER BY n), '[]')
                 FROM jsonb_array_elements({name}) WITH ORDINALITY AS list (item, n)
                 WHERE jsonb_typeof(item) = 'object')
         END)::{}, {empty})",
        kept(&name),
        kept("item"),
        found.type_name,
    )
}
