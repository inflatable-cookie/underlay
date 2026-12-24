//! The SQL that says which rows are about one person, made from the register.

use std::collections::BTreeSet;

use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

use crate::catalog::Catalog;
use crate::class::{About, Also, LeadsTo, Table};
use crate::register::Entry;
use crate::requests::{KnownAs, KnownAsKind};
use crate::rows::{condition, quote, target_of};

/// The one whose rows are looked for, as the values of `$1`, `$2` and `$3`.
#[derive(Clone)]
pub(crate) struct Whom {
    pub person: Option<String>,
    pub known_as: Json<Vec<KnownAs>>,
    pub request: Uuid,
}

impl Whom {
    /// Someone who is looked for by their ID alone.
    pub fn person(person: Uuid) -> Self {
        Self {
            person: Some(person.to_string()),
            known_as: Json(Vec::new()),
            request: Uuid::nil(),
        }
    }
}

/// An address as contract 061 compares them: `A`-`Z` in lower case and the domain in ASCII
/// form. Spaces, invisible marks and a last full stop, which can come with a pasted one, are
/// left out. So all spellings of one address are equal.
pub(crate) fn canonical(address: &str) -> String {
    let unseen = |c| {
        matches!(c, '\u{AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
    };
    let odd = |c: char| c.is_whitespace() || unseen(c);
    let address = address.trim_matches(odd);
    let encoded = address.rsplit_once('@').and_then(|(name, domain)| {
        let domain = idna::domain_to_ascii(domain.trim_matches(odd)).ok()?;
        let name = name.trim_matches(odd).to_ascii_lowercase();
        Some(format!("{name}@{}", domain.trim_end_matches('.')))
    });
    encoded.unwrap_or_else(|| address.to_ascii_lowercase())
}

/// Each thing in a JSON list, as `one`. Anything else is an empty list.
fn elements(column: &str) -> String {
    format!(
        "CROSS JOIN LATERAL jsonb_array_elements(
             CASE jsonb_typeof({column}) WHEN 'array' THEN {column} ELSE '[]' END) AS one"
    )
}

/// Postgres must know the type of each value, and few tables need all three.
pub(crate) const GIVEN: &str = "given AS (SELECT $1::text, $2::jsonb, $3::uuid)";

/// The SQL that finds one person's rows. `$1` is their ID, `$2` what they are known as, and
/// `$3` the request this is for.
pub(crate) struct Whose<'a> {
    pub entries: &'a [Entry<'a>],
    pub catalog: &'a Catalog,
}

/// Does a row lead to them, by the table's first way and by its second?
pub(crate) struct Theirs {
    pub first: String,
    pub second: Option<String>,
}

impl Theirs {
    pub fn either(&self) -> String {
        match &self.second {
            Some(second) => format!("({} OR {second})", self.first),
            None => self.first.clone(),
        }
    }
}

impl Whose<'_> {
    /// The person to look for in these tables. Rows may spell the domain of an address in
    /// many ways that Postgres cannot compare, so each spelling that they have is added.
    pub async fn whom(
        &self,
        conn: &mut PgConnection,
        tables: &[&Table],
        (request, person): (Uuid, Option<Uuid>),
        known_as: &[KnownAs],
    ) -> Result<Whom, sqlx::Error> {
        let addresses = { known_as.iter() }.filter(|one| one.kind == KnownAsKind::Address);
        let addresses: Vec<_> = addresses.map(|one| (canonical(&one.value), one)).collect();
        let names = { addresses.iter() }.filter_map(|(address, _)| address.rsplit_once('@'));
        let names: Vec<&str> = names.map(|(name, _)| name).collect();
        let mut all = known_as.to_vec();
        if !names.is_empty() {
            // An account's own may not be in ASCII, where a row is.
            let mut spellings: BTreeSet<String> = { addresses.iter() }
                .map(|(address, _)| address.clone())
                .collect();
            for sql in self.spellings(tables) {
                let found: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
                    .bind(&names)
                    .fetch_all(&mut *conn)
                    .await?;
                spellings.extend(found);
            }
            for value in spellings {
                let address = canonical(&value);
                let same = { addresses.iter() }.filter(|(known, _)| *known == address);
                all.extend(same.map(|(_, one)| KnownAs {
                    value: value.clone(),
                    ..(*one).clone()
                }));
            }
        }
        Ok(Whom {
            person: person.map(|person| person.to_string()),
            known_as: Json(all),
            request,
        })
    }

    /// The SQL that reads each address that Postgres may not compare rightly and that has one of
    /// the names in `$1` somewhere, from every table by which a row of these may lead to a person.
    fn spellings(&self, tables: &[&Table]) -> BTreeSet<String> {
        let mut waiting = tables.to_vec();
        let mut seen = BTreeSet::new();
        let mut all = BTreeSet::new();
        while let Some(table) = waiting.pop() {
            match table.leads_to {
                LeadsTo::PersonOrAddress { address, .. } => {
                    let column = format!("t.{}", quote(address));
                    let (value, list) = match self.catalog.type_of(table.name, address) {
                        Some("jsonb") => ("one ->> 'value'".to_owned(), elements(&column)),
                        _ => (format!("{column}::text"), String::new()),
                    };
                    all.insert(format!(
                        r#"SELECT DISTINCT value
                           FROM (SELECT ({value}) COLLATE "C" AS value FROM {} t {list}) AS it
                           WHERE value ~ '[^\x21-\x7E]|\.$'
                               AND EXISTS (SELECT FROM unnest($1::text[]) AS name
                                   WHERE strpos(lower(value), name) > 0)"#,
                        quote(table.name),
                    ));
                }
                LeadsTo::Row { table: next, .. } if seen.insert(next) => {
                    let owners = { self.entries.iter() }.map(|entry| entry.table);
                    waiting.extend(owners.filter(|table| table.owns_rows && table.name == next));
                }
                _ => {}
            }
        }
        all
    }

    /// Each row as one JSON object. None if the entry exports nothing.
    pub fn rows(&self, entry: &Entry<'_>) -> Option<String> {
        let table = entry.table;
        let columns = |about: Option<About>| -> Vec<String> {
            { entry.columns.iter().map(|(_, column)| column) }
                .filter(|column| column.exported && column.about == about)
                .map(|column| format!("t.{}", quote(column.name)))
                .collect()
        };
        let object = |columns: Vec<String>| match columns.is_empty() {
            true => "'{}'::jsonb".to_owned(),
            false => format!(
                "(SELECT to_jsonb(it) FROM (SELECT {}) AS it)",
                columns.join(", ")
            ),
        };
        let [both, first, second] = [None, Some(About::First), Some(About::Second)].map(columns);
        if both.is_empty() && first.is_empty() && second.is_empty() {
            return None;
        }
        let theirs = self.theirs(table, "t");
        let row = match &theirs.second {
            None => object(both),
            // What is about the other person is never read out of the database.
            Some(is_second) => format!(
                "{} || CASE WHEN {} THEN {} ELSE '{{}}' END
                     || CASE WHEN {is_second} THEN {} ELSE '{{}}' END",
                object(both),
                theirs.first,
                object(first),
                object(second),
            ),
        };
        Some(format!(
            "WITH {GIVEN} SELECT {row} FROM {} t WHERE ({}) AND {}",
            quote(table.name),
            condition(table),
            theirs.either(),
        ))
    }

    pub fn theirs(&self, table: &Table, alias: &str) -> Theirs {
        let second = |also: Also| {
            let is_second = self.is_person(table, also.person, alias);
            format!("(({}) IS TRUE AND {is_second})", also.when)
        };
        Theirs {
            first: self.first(table, alias, &mut vec![table.name]),
            second: table.also.map(second),
        }
    }

    /// Does this row lead to them by the table's first way?
    fn first<'t>(&self, table: &'t Table, alias: &str, path: &mut Vec<&'t str>) -> String
    where
        Self: 't,
    {
        match table.leads_to {
            LeadsTo::Person(column) => self.is_person(table, column, alias),
            LeadsTo::PersonOrAddress {
                person,
                address,
                written_at,
            } => {
                let mut own = self.is_person(table, person, alias);
                if table.name == "privacy.request" {
                    // It says so itself, whenever it was received.
                    own = format!("({own} OR {alias}.id = $3)");
                }
                // An address counts only where the row names nobody, and only in the time
                // that staff confirmed.
                format!(
                    r#"({own} OR ({alias}.{person} IS NULL AND EXISTS (
                        SELECT FROM jsonb_to_recordset($2::jsonb)
                            AS known (kind text, value text, "from" timestamptz, "to" timestamptz)
                        WHERE {alias}.{written_at} >= known."from"
                            AND {alias}.{written_at} < known."to" AND {})))"#,
                    self.is_known(table, address, alias),
                    person = quote(person),
                    written_at = quote(written_at),
                )
            }
            LeadsTo::Row { key, table: next } if !path.contains(&next) => {
                let up = format!("p{}", path.len());
                path.push(next);
                let owners = { self.entries.iter() }
                    .filter(|entry| entry.table.owns_rows && entry.table.name == next)
                    .map(|entry| {
                        let theirs = self.first(entry.table, &up, path);
                        format!("(({}) AND {theirs})", condition(entry.table))
                    });
                let owners = owners.collect::<Vec<_>>().join(" OR ");
                path.pop();
                if owners.is_empty() {
                    return "FALSE".to_owned();
                }
                let target = target_of(&self.catalog.foreign_keys, table.name, key, next);
                // Never null, or a row with no key would be neither theirs nor not.
                format!(
                    "({alias}.{key} IS NOT NULL AND {alias}.{key} IN (
                         SELECT {up}.{target} FROM {} {up}
                         WHERE {up}.{target} IS NOT NULL AND ({owners})))",
                    quote(next),
                    key = quote(key),
                    target = quote(target),
                )
            }
            _ => "FALSE".to_owned(),
        }
    }

    /// Is what this column holds the one in `known`? A JSON column holds a list of them.
    pub fn is_known(&self, table: &Table, address: &str, alias: &str) -> String {
        let column = format!("{alias}.{}", quote(address));
        let same = |value: &str| {
            format!(
                r#"CASE known.kind WHEN 'address'
                    THEN lower({value} COLLATE "C") = lower(known.value COLLATE "C")
                    ELSE {value} = known.value END"#
            )
        };
        if self.catalog.type_of(table.name, address) != Some("jsonb") {
            return same(&format!("{column}::text"));
        }
        format!(
            "EXISTS (SELECT FROM jsonb_array_elements(
                 CASE jsonb_typeof({column}) WHEN 'array' THEN {column} ELSE '[]' END) AS one
             WHERE one ->> 'kind' = known.kind AND {})",
            same("(one ->> 'value')"),
        )
    }

    fn is_person(&self, table: &Table, column: &str, alias: &str) -> String {
        let is_uuid = self.catalog.type_of(table.name, column) == Some("uuid");
        let column = format!("{alias}.{}", quote(column));
        // So that an index can find them.
        if is_uuid {
            format!("coalesce({column} = $1::text::uuid, FALSE)")
        } else {
            format!("coalesce(lower({column}::text) = $1::text, FALSE)")
        }
    }
}
