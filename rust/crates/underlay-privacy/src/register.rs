//! Every part's classes, added together.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::class::{Class, Column, LeadsTo, OnDelete, Table, Tables};

/// The full list of classes, tables and columns in one product.
#[derive(Debug, Clone, Default)]
pub struct Register {
    pub(crate) parts: Vec<Tables>,
    pub(crate) old_names: Vec<(&'static str, &'static str)>,
    /// Worked out when it is first needed.
    pub(crate) led_through: OnceLock<BTreeMap<&'static str, BTreeSet<&'static str>>>,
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

    /// The columns by which these rows, or these columns, lead to someone.
    pub fn leads_by(&self) -> Vec<&'static str> {
        let mut by = self.table.leads_to.columns();
        by.extend(self.table.also.map(|also| also.person));
        by
    }

    /// Does a deletion of these take away what this column says?
    fn takes(&self, column: &str) -> bool {
        match self.on_delete() {
            Some(OnDelete::Delete) => true,
            Some(OnDelete::Blank) => self.column(column).is_some_and(Column::is_blanked),
            _ => false,
        }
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
            led_through: OnceLock::new(),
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

    /// Classes whose rows, or columns on another class's rows, lead to a person only through
    /// rows of this one, which a deletion takes the person off. They must be cleared first,
    /// and what holds them holds it.
    pub(crate) fn led_through(&self, class: &str) -> &BTreeSet<&'static str> {
        const NONE: &BTreeSet<&str> = &BTreeSet::new();
        let all = self.led_through.get_or_init(|| self.find_led_through());
        all.get(class).unwrap_or(NONE)
    }

    fn find_led_through(&self) -> BTreeMap<&'static str, BTreeSet<&'static str>> {
        let entries = self.entries();
        let mut all: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for entry in &entries {
            let Some(class) = entry.class else { continue };
            let mut takers = BTreeSet::new();
            let mut ends = false;
            // From row to row, with every class that may own the next one.
            let mut hanging = vec![entry];
            let mut seen = BTreeSet::new();
            while let Some(one) = hanging.pop() {
                // Classes that share a table by a condition have different rows of it.
                let same_rows = entries.iter().filter(|other| {
                    other.table.name == one.table.name
                        && (std::ptr::eq(*other, one)
                            || !(other.table.owns_rows && one.table.owns_rows))
                });
                let by = one.leads_by();
                let taking = same_rows.filter(|other| by.iter().any(|by| other.takes(by)));
                takers.extend(taking.filter_map(|other| Some(other.class?.name)));
                let LeadsTo::Row { table, key } = one.table.leads_to else {
                    ends = true;
                    continue;
                };
                // The key may say that the next row is in the same class.
                let stays = one.column(key).is_some_and(|key| key.same_class);
                let inside = one.class.filter(|_| stays).map(|class| class.name);
                if seen.insert((table, inside)) {
                    hanging.extend(entries.iter().filter(|other| {
                        other.table.owns_rows
                            && other.table.name == table
                            && inside.is_none_or(|inside| other.is_class(inside))
                    }));
                }
            }
            takers.remove(class.name);
            // A chain that ends nowhere leads to nobody.
            for other in takers.into_iter().filter(|_| ends) {
                all.entry(other).or_default().insert(class.name);
            }
        }
        all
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

/// Sign-in methods move elsewhere when someone removes one, or an account closes.
const MOVED: [&str; 2] = ["auth.credential", "auth.totp_credential"];

/// Does following each row to the row it hangs on end at a person?
pub(crate) fn leads_to_person(entries: &[Entry<'_>], table: &Table) -> bool {
    let mut leads_to = table.leads_to;
    for _ in 0..=entries.len() {
        match leads_to {
            LeadsTo::Person(_) | LeadsTo::PersonOrAddress { .. } => return true,
            LeadsTo::Nobody | LeadsTo::Unsorted => return false,
            LeadsTo::Row { table: next, .. }
                if MOVED.contains(&next) && !table.name.starts_with("auth.") =>
            {
                return false
            }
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
