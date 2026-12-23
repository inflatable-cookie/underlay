//! The first version of a register, with nothing decided.

use std::fmt::Write;

use sqlx::PgConnection;

use crate::catalog::Catalog;
use crate::register::Register;

/// Write Rust for every table, column, view and delete trigger that `register`
/// does not list. It guesses nothing: each is `Unsorted`, which
/// [`Register::check`] refuses until someone decides.
///
/// # Errors
///
/// The catalogue could not be read.
pub async fn draft(conn: &mut PgConnection, register: &Register) -> Result<String, sqlx::Error> {
    let catalog = Catalog::read(conn).await?;
    let entries = register.entries();
    let mut out = String::from("Tables {\n    part: \"product\",\n    classes: vec![\n");
    for table in &catalog.tables {
        let name = table.name.as_str();
        if table.is_view {
            if !register.classes().any(|class| class.views.contains(&name)) {
                class(&mut out, name, &format!("views: vec![{name:?}]"));
            }
            continue;
        }
        let listed: Vec<_> = entries.iter().filter(|e| e.table.name == name).collect();
        let mut body = String::new();
        for column in catalog.columns_of(name) {
            if !listed.iter().any(|e| e.column(&column.name).is_some()) {
                let _ = write!(
                    body,
                    "\n{INDENT}.columns({:?}, Kind::Unsorted)",
                    column.name
                );
            }
        }
        for trigger in &catalog.delete_triggers {
            let known = |e: &&crate::register::Entry<'_>| {
                e.table.delete_triggers.contains(&trigger.name.as_str())
            };
            if trigger.table_name == name && !listed.iter().any(known) {
                let _ = write!(body, "\n{INDENT}.delete_trigger({:?})", trigger.name);
            }
        }
        if !listed.is_empty() {
            if body.is_empty() {
                continue;
            }
            // Another class owns the rows. The check says if these must join it.
            let _ = write!(body, "\n{INDENT}.columns_only()");
        }
        let tables = format!("tables: vec![Table::new({name:?}, LeadsTo::Unsorted){body}]");
        class(&mut out, name, &tables);
    }
    out.push_str("    ],\n    ..Tables::default()\n}\n");
    Ok(out)
}

const INDENT: &str = "                ";

/// A class is one table until someone decides otherwise.
fn class(out: &mut String, name: &str, body: &str) {
    let _ = write!(
        out,
        "        Class {{\n            {body},\n            ..Class::unsorted({name:?})\n        }},\n"
    );
}
