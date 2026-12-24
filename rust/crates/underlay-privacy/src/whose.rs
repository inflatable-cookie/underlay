//! The SQL that says which rows are about one person, made from the register.

use sqlx::types::Json;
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
    pub fn new(request: Uuid, person: Option<Uuid>, known_as: &[KnownAs]) -> Self {
        // A row may have a domain in letters that are not ASCII. Requests have only `xn--`.
        let in_letters = |one: &KnownAs| {
            let (name, domain) = one.value.rsplit_once('@')?;
            let (letters, result) = idna::domain_to_unicode(domain);
            let is_other = result.is_ok() && !letters.eq_ignore_ascii_case(domain);
            (one.kind == KnownAsKind::Address && is_other).then(|| KnownAs {
                value: format!("{name}@{letters}"),
                ..one.clone()
            })
        };
        let mut all = known_as.to_vec();
        all.extend(known_as.iter().filter_map(in_letters));
        Self {
            person: person.map(|person| person.to_string()),
            known_as: Json(all),
            request,
        }
    }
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
