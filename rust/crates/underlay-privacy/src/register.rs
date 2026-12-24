//! Every part's classes, added together.

use std::collections::BTreeSet;

use crate::class::{Class, Column, LeadsTo, OnDelete, Table, Tables};

/// The full list of classes, tables and columns in one product.
#[derive(Debug, Clone, Default)]
pub struct Register {
    pub(crate) parts: Vec<Tables>,
    pub(crate) old_names: Vec<(&'static str, &'static str)>,
}

/// One table as one class lists it, with the columns that joined it.
pub(crate) struct Entry<'a> {
    pub part: &'static str,
    /// None for a table with nothing personal.
    pub class: Option<&'a Class>,
    pub table: &'a Table,
    /// Each with the part that lists it.
    pub columns: Vec<(&'static str, &'a Column)>,
}

impl Entry<'_> {
    pub fn is_class(&self, name: &str) -> bool {
        self.class.is_some_and(|class| class.name == name)
    }

    /// Are these rows, and not only columns, in the class called `name`?
    pub fn owns(&self, name: &str) -> bool {
        self.table.owns_rows && self.is_class(name)
    }

    /// What a deletion does with these rows.
    pub fn on_delete(&self) -> Option<OnDelete> {
        self.class.map(|class| match class.on_delete {
            OnDelete::Blank if self.table.deletes_rows => OnDelete::Delete,
            other => other,
        })
    }

    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns
            .iter()
            .map(|(_, column)| *column)
            .find(|column| column.name == name)
    }
}

impl Register {
    pub fn new(parts: Vec<Tables>) -> Self {
        Self {
            parts,
            old_names: Vec::new(),
        }
    }

    /// Say what a class was called before, or which class its rows came from.
    /// Do this before any row is copied. Holds and steps under an old name then
    /// count for this class too.
    pub fn renamed(mut self, class: &'static str, old_name: &'static str) -> Self {
        self.old_names.push((class, old_name));
        self
    }

    /// Every name a class's holds and steps may be under, in order.
    ///
    /// If an old name was itself renamed, the names before it count too, so
    /// splitting a class that was once renamed cannot drop a hold.
    pub fn names_of(&self, class: &str) -> BTreeSet<&'static str> {
        let mut names: BTreeSet<_> = self
            .classes()
            .map(|class| class.name)
            .filter(|name| *name == class)
            .collect();
        loop {
            let before = names.len();
            for (class, old_name) in &self.old_names {
                if names.contains(class) {
                    names.insert(old_name);
                }
            }
            if names.len() == before {
                return names;
            }
        }
    }

    pub(crate) fn classes(&self) -> impl Iterator<Item = &Class> {
        self.parts.iter().flat_map(|part| &part.classes)
    }

    pub(crate) fn class(&self, name: &str) -> Option<&Class> {
        self.classes().find(|class| class.name == name)
    }

    pub(crate) fn entries(&self) -> Vec<Entry<'_>> {
        let mut entries = Vec::new();
        for part in &self.parts {
            let classed = part
                .classes
                .iter()
                .flat_map(|class| class.tables.iter().map(move |table| (Some(class), table)));
            let plain = part.plain.iter().map(|table| (None, table));
            entries.extend(classed.chain(plain).map(|(class, table)| Entry {
                part: part.part,
                class,
                table,
                columns: table.columns.iter().map(|c| (part.part, c)).collect(),
            }));
        }
        for part in &self.parts {
            for joined in &part.joined {
                for entry in &mut entries {
                    if entry.table.name == joined.name && entry.table.owns_rows {
                        let columns = joined.columns.iter().map(|c| (part.part, c));
                        entry.columns.extend(columns);
                    }
                }
            }
        }
        entries
    }
}

/// Does following each row to the row it hangs on end at a person?
pub(crate) fn leads_to_person(entries: &[Entry<'_>], table: &Table) -> bool {
    let mut leads_to = table.leads_to;
    for _ in 0..=entries.len() {
        match leads_to {
            LeadsTo::Person(_) | LeadsTo::PersonOrAddress { .. } => return true,
            LeadsTo::Nobody | LeadsTo::Unsorted => return false,
            LeadsTo::Row { table, .. } => {
                let Some(next) =
                    { entries.iter() }.find(|e| e.table.owns_rows && e.table.name == table)
                else {
                    return false;
                };
                leads_to = next.table.leads_to;
            }
        }
    }
    false
}
