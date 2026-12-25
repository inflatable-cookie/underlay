//! An old row and all that points at it, followed one table at a time.
//!
//! A delete locks each row before it looks for what points at it, so nothing with a
//! foreign key can be added behind it. Only a row that was looked at is ever deleted.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use sqlx::{AssertSqlSafe, PgConnection};

use crate::class::Kind;
use crate::error::PrivacyResult;
use crate::files::drop_files;
use crate::holds::Held;
use crate::register::Entry;
use crate::rows::{condition, list, quote, Rows};

/// Old rows followed at once: in a delete, and in a count, which locks nothing.
const BATCH: i64 = 500;
const COUNTED: i64 = 1000;
/// How long a chain of rows is followed. New holds wait meanwhile.
const LONGEST: usize = 1000;

/// Where a delete has got to: which dated table, and the date and place of the last
/// old row it looked at. It starts with the newest, as those that point at others mostly
/// are. One that could not go is not looked at again in this run.
#[derive(Default)]
pub(crate) struct Position {
    table: usize,
    after: Option<(String, String)>,
}

struct Row<'a> {
    table: &'a str,
    place: String,
    /// It is old itself, and not held.
    due: bool,
    /// What points at it has been, or is about to be, looked for.
    followed: bool,
    /// It must stay, because that took too long.
    stays: bool,
    points_at: Vec<usize>,
    /// Which rows point at this one, and whether they hang on it.
    pointed_at_by: Vec<(usize, bool)>,
}

/// Two partitions can use the same `ctid`.
pub(crate) fn place(alias: &str) -> String {
    format!("{alias}.tableoid::bigint || ':' || {alias}.ctid")
}

/// Only these rows, by their places in parameter `n`. The first test finds them fast.
pub(crate) fn only(alias: &str, n: usize) -> String {
    format!(
        "{alias}.ctid = ANY (ARRAY(SELECT split_part(at, ':', 2)::tid FROM unnest(${n}::text[]) AS at))
         AND {} = ANY (${n})",
        place(alias)
    )
}

impl<'a> Rows<'a> {
    fn old_rows(&self, entry: &Entry<'a>, date: &str, cutoff: &str, held: &Held) -> String {
        format!(
            "FROM {} t WHERE ({}) AND t.{} < {cutoff} AND NOT {}",
            quote(entry.table.name),
            condition(entry.table),
            quote(date),
            self.is_held(entry.table, "t", held),
        )
    }

    /// How many old rows that are not held must stay, because of what points at them.
    pub(crate) async fn count_blocked(
        &self,
        conn: &mut PgConnection,
        entry: &Entry<'a>,
        date: &str,
        cutoff: DateTime<Utc>,
        held: &Held,
    ) -> Result<i64, sqlx::Error> {
        if !self.links.iter().any(|link| link.to == entry.table.name) {
            return Ok(0);
        }
        // A cursor takes no parameters.
        let literal = format!("'{}'::timestamptz", cutoff.to_rfc3339());
        let old = self.old_rows(entry, date, &literal, held);
        let cursor = format!("DECLARE old_rows CURSOR FOR SELECT {} {old}", place("t"));
        sqlx::raw_sql(AssertSqlSafe(cursor))
            .execute(&mut *conn)
            .await?;
        let mut blocked = 0;
        loop {
            let page = format!("FETCH {COUNTED} FROM old_rows");
            let page: Vec<String> = sqlx::query_scalar(AssertSqlSafe(page))
                .persistent(false)
                .fetch_all(&mut *conn)
                .await?;
            if page.is_empty() {
                break;
            }
            let count = page.len();
            let rows = self.follow(conn, entry, page, cutoff, held, false).await?;
            let going = settle(&rows);
            blocked += going[..count].iter().filter(|goes| !**goes).count();
        }
        sqlx::raw_sql("CLOSE old_rows").execute(conn).await?;
        Ok(i64::try_from(blocked).unwrap_or(i64::MAX))
    }

    /// Delete the next old rows that are not held or needed, with all that goes with
    /// them. Says how many old ones went, or `None` once there are no more. Leaves
    /// those someone else has locked for next time.
    pub(crate) async fn delete_old(
        &self,
        conn: &mut PgConnection,
        cutoff: DateTime<Utc>,
        held: &Held,
        at_most: i64,
        position: &mut Position,
    ) -> PrivacyResult<Option<i64>> {
        while let Some((entry, date)) = self.dated().nth(position.table) {
            let (place, date_at) = (place("t"), format!("t.{}::timestamptz", quote(date)));
            let sql = format!(
                "SELECT {date_at}::text, {place} {}
                     AND ($2::text IS NULL OR ({date_at}, {place}) < ($2::timestamptz, $3))
                 ORDER BY {date_at} DESC, {place} DESC LIMIT $4 FOR UPDATE OF t SKIP LOCKED",
                self.old_rows(entry, date, "$1", held),
            );
            let (after, place) = position.after.take().unzip();
            let mut page: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(sql))
                .bind(cutoff)
                .bind(after)
                .bind(place)
                .bind(BATCH)
                .fetch_all(&mut *conn)
                .await?;
            if page.is_empty() {
                position.table += 1;
                continue;
            }
            position.after = page.last().cloned();
            loop {
                let places = page.iter().map(|(_, place)| place.clone()).collect();
                let rows = self.follow(conn, entry, places, cutoff, held, true).await?;
                let going = settle(&rows);
                let going: Vec<_> = { rows.iter().zip(going) }
                    .filter_map(|(row, goes)| goes.then_some(row))
                    .collect();
                // Old rows that point at these go too, and could be more than allowed.
                let old = going.iter().filter(|row| row.due).count();
                let old = i64::try_from(old).unwrap_or(i64::MAX);
                if old <= at_most {
                    let mut places: BTreeMap<&str, Vec<String>> = BTreeMap::new();
                    for row in going {
                        places.entry(row.table).or_default().push(row.place.clone());
                    }
                    let gone = self.delete(conn, &places).await?;
                    drop_files(conn, gone.files, None).await?;
                    return Ok(Some(old));
                }
                page.truncate(page.len() / 2);
                position.after = page.last().cloned().or(position.after.take());
            }
        }
        Ok(None)
    }

    /// These old rows first, then every row that points at them, and at those. A count
    /// takes it that the end of a very long chain can go. A delete leaves the chain.
    async fn follow(
        &self,
        conn: &mut PgConnection,
        entry: &Entry<'a>,
        places: Vec<String>,
        cutoff: DateTime<Utc>,
        held: &Held,
        lock: bool,
    ) -> Result<Vec<Row<'a>>, sqlx::Error> {
        let new = |table, place, due| Row {
            table,
            place,
            due,
            followed: due,
            stays: false,
            points_at: Vec::new(),
            pointed_at_by: Vec::new(),
        };
        let table = entry.table.name;
        let mut rows: Vec<Row<'a>> = { places.into_iter() }
            .map(|place| new(table, place, true))
            .collect();
        let mut known: HashMap<(&str, String), usize> = { rows.iter().enumerate() }
            .map(|(n, row)| ((row.table, row.place.clone()), n))
            .collect();
        let mut next: Vec<usize> = (0..rows.len()).collect();
        for round in 0.. {
            if round == LONGEST {
                next.iter().for_each(|n| rows[*n].stays = lock);
                break;
            }
            let mut places: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for row in next.drain(..).map(|n| &rows[n]) {
                places.entry(row.table).or_default().push(row.place.clone());
            }
            if places.is_empty() {
                break;
            }
            for link in &self.links {
                let Some(places) = places.get(link.to) else {
                    continue;
                };
                let (along, due) = self.judge(link, "c", held);
                let sql = format!(
                    "SELECT {}, {}, {along}, {due} FROM {} c JOIN {} p ON ({}) = ({})
                     WHERE $1::timestamptz IS NOT NULL AND {} {}",
                    place("p"),
                    place("c"),
                    quote(link.from),
                    quote(link.to),
                    list("c", &link.columns),
                    list("p", &link.targets),
                    only("p", 2),
                    if lock { "FOR UPDATE OF c" } else { "" },
                );
                let found: Vec<(String, String, bool, bool)> = sqlx::query_as(AssertSqlSafe(sql))
                    .bind(cutoff)
                    .bind(places)
                    .fetch_all(&mut *conn)
                    .await?;
                for (parent, place, hangs, due) in found {
                    // A locked row does not move, so its parent is always known.
                    let Some(&parent) = known.get(&(link.to, parent)) else {
                        continue;
                    };
                    let child = *{ known.entry((link.from, place.clone())) }.or_insert(rows.len());
                    if child == rows.len() {
                        rows.push(new(link.from, place, due));
                        next.extend(due.then_some(child));
                    }
                    // What points at a row that stays does not matter.
                    if hangs && !std::mem::replace(&mut rows[child].followed, true) {
                        next.push(child);
                    }
                    rows[child].points_at.push(parent);
                    rows[parent].pointed_at_by.push((child, hangs));
                }
            }
        }
        Ok(rows)
    }

    /// All in one statement, so rows may point at each other in any way. The caller drops
    /// the files.
    pub(crate) async fn delete(
        &self,
        conn: &mut PgConnection,
        places: &BTreeMap<&str, Vec<String>>,
    ) -> PrivacyResult<Gone> {
        let mut all = Gone::default();
        if places.is_empty() {
            return Ok(all);
        }
        let (mut deletes, mut gone, mut stores) = (Vec::new(), Vec::new(), Vec::new());
        for (n, table) in places.keys().enumerate() {
            let (mut ours, mut keys) = (Vec::new(), Vec::new());
            let entries = self.entries.iter().filter(|e| e.table.name == *table);
            for (_, column) in entries.flat_map(|e| &e.columns) {
                if let Kind::File { store } = column.kind {
                    ours.push(store);
                    keys.push(format!("t.{}::text", quote(column.name)));
                }
            }
            // From the rows as they went, so a file named a moment ago is not lost.
            deletes.push(format!(
                "d{n} AS (DELETE FROM {} t WHERE {} RETURNING ARRAY[{}]::text[] AS keys)",
                quote(table),
                only("t", n + 1),
                keys.join(", "),
            ));
            gone.push(format!("SELECT {n}::bigint, keys FROM d{n}"));
            stores.push((*table, ours));
        }
        let sql = format!("WITH {} {}", deletes.join(", "), gone.join(" UNION ALL "));
        let mut query = sqlx::query_as(AssertSqlSafe(sql));
        for places in places.values() {
            query = query.bind(places);
        }
        let gone: Vec<(i64, Vec<Option<String>>)> = query.fetch_all(&mut *conn).await?;
        for (n, keys) in gone {
            let (table, stores) = &stores[usize::try_from(n).unwrap_or_default()];
            *all.rows.entry((*table).to_owned()).or_default() += 1;
            for (store, key) in stores.iter().zip(keys) {
                all.files.extend(key.map(|key| ((*store).to_owned(), key)));
            }
        }
        Ok(all)
    }
}

/// What a delete or a clearing did: how many rows of each table changed, and the files
/// they named.
#[derive(Default)]
pub(crate) struct Gone {
    pub rows: BTreeMap<String, i64>,
    pub files: Vec<(String, String)>,
}

/// Which rows go. One goes if it is old or hangs on one that goes, and everything that
/// points at it goes too.
fn settle(rows: &[Row<'_>]) -> Vec<bool> {
    let mut stays = vec![false; rows.len()];
    let mut keeps: Vec<usize> = (0..rows.len()).filter(|n| rows[*n].stays).collect();
    loop {
        // Whatever a row that stays points at must stay as well.
        while let Some(row) = keeps.pop() {
            if !std::mem::replace(&mut stays[row], true) {
                keeps.extend(&rows[row].points_at);
            }
        }
        let mut goes: Vec<bool> = { rows.iter().zip(&stays) }
            .map(|(row, stays)| row.due && !stays)
            .collect();
        let mut next: Vec<usize> = (0..rows.len()).filter(|n| goes[*n]).collect();
        while let Some(row) = next.pop() {
            for &(child, hangs) in &rows[row].pointed_at_by {
                if hangs && !stays[child] && !goes[child] {
                    goes[child] = true;
                    next.push(child);
                }
            }
        }
        let going = (0..rows.len()).filter(|n| goes[*n]);
        let pointing = going.flat_map(|n| &rows[n].pointed_at_by);
        keeps.extend(pointing.map(|(child, _)| *child).filter(|n| !goes[*n]));
        if keeps.is_empty() {
            return goes;
        }
    }
}
