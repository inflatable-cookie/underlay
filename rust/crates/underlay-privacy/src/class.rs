//! What a part says about its tables. Everything starts `Unsorted`, and the
//! check fails until someone has decided.

/// The tables of one part, described as data.
///
/// The part whose migration makes a table owns its rows, and only that part
/// deletes them.
#[derive(Debug, Clone, Default)]
pub struct Tables {
    pub part: &'static str,
    pub classes: Vec<Class>,
    /// Tables with nothing personal. They are listed so that a personal column
    /// added to one is caught.
    pub plain: Vec<Table>,
    /// Columns this part added to a row its owner deletes. They go, or are held,
    /// with the row. Only the name and columns of each table are read.
    ///
    /// On a row that stays, use a class of your own with
    /// [`Table::columns_only`] instead.
    pub joined: Vec<Table>,
}

/// One sort of personal data with one rule.
///
/// Start from [`Class::unsorted`], so a decision left out is refused.
#[derive(Debug, Clone)]
pub struct Class {
    /// Stored in holds and steps. To change it, see
    /// [`Register::renamed`](crate::Register::renamed).
    pub name: &'static str,
    pub tables: Vec<Table>,
    /// Materialised views to refresh after clearing.
    pub views: Vec<&'static str>,
    pub on_delete: OnDelete,
    pub limit: Limit,
    pub export: Export,
    /// Classes that must be cleared first.
    pub after: Vec<&'static str>,
    pub hold: CanHold,
}

impl Class {
    /// A class with nothing decided.
    pub fn unsorted(name: &'static str) -> Self {
        Self {
            name,
            tables: Vec::new(),
            views: Vec::new(),
            on_delete: OnDelete::Unsorted,
            limit: Limit::Unsorted,
            export: Export::Unsorted,
            after: Vec::new(),
            hold: CanHold::Unsorted,
        }
    }
}

/// What happens to a class when its person is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDelete {
    Unsorted,
    Delete,
    /// Clear the columns marked [`Column::blanked`] and keep the row, except in
    /// tables marked [`Table::rows_deleted`].
    Blank,
    /// The reason is shown to the person.
    Keep {
        reason: &'static str,
    },
}

/// When rows go by themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    Unsorted,
    /// This long after each table's [`Table::counts_from`] column.
    After(Period),
    /// With the row it hangs on, in this class.
    WithRow(&'static str),
    None {
        why: &'static str,
    },
}

/// A length of time, in calendar units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Days(u32),
    Months(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Export {
    Unsorted,
    /// The columns marked [`Column::exported`].
    Marked,
    LeftOut {
        why: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanHold {
    Unsorted,
    /// Every delete of it asks first.
    Yes,
    No {
        why: &'static str,
    },
}

/// How a row leads to a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadsTo {
    Unsorted,
    /// This column holds the person's ID. A row where it is null names nobody.
    Person(&'static str),
    /// As `Person`, but some rows hold only an address or old ID. `written_at`
    /// says when such a row was written.
    PersonOrAddress {
        person: &'static str,
        address: &'static str,
        written_at: &'static str,
    },
    /// The row in `table` that `key` points at. It is the same person's.
    Row {
        key: &'static str,
        table: &'static str,
    },
    /// No column leads to one person.
    Nobody,
}

impl LeadsTo {
    /// The row's own columns that say whose it is.
    pub(crate) fn columns(&self) -> Vec<&'static str> {
        match *self {
            Self::Person(person) => vec![person],
            Self::PersonOrAddress {
                person, address, ..
            } => vec![person, address],
            Self::Row { key, .. } => vec![key],
            Self::Nobody | Self::Unsorted => Vec::new(),
        }
    }
}

/// A second person some rows are about, such as whom an audit row says was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Also {
    /// The column that holds their ID.
    pub person: &'static str,
    /// SQL that is true where it does.
    pub when: &'static str,
}

/// Whom a column is about, on a table with [`Table::also`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum About {
    /// The one the table [leads to](LeadsTo).
    First,
    /// The one [`Also`] names.
    Second,
}

#[derive(Debug, Clone)]
pub struct Table {
    /// With its schema, such as `acme.answer`.
    pub name: &'static str,
    pub leads_to: LeadsTo,
    pub also: Option<Also>,
    pub columns: Vec<Column>,
    /// SQL that is true for these rows, when several classes of one part share the
    /// table, or one class lists it twice. Each row must match exactly one.
    pub condition: Option<&'static str>,
    pub counts_from: Option<&'static str>,
    /// Triggers and rules that run on a delete.
    pub delete_triggers: Vec<&'static str>,
    /// These rows are deleted, although the class is [`OnDelete::Blank`].
    pub deletes_rows: bool,
    /// The class's time limit does not reach these rows, such as a live sign-in
    /// method beside removed ones.
    pub untimed: bool,
    /// False for a class that has only some columns on another part's table.
    pub owns_rows: bool,
    /// Short plain-words note shown beside this table's file in an export's `index.html`.
    pub export_note: Option<&'static str>,
}

impl Table {
    pub fn new(name: &'static str, leads_to: LeadsTo) -> Self {
        Self {
            name,
            leads_to,
            also: None,
            columns: Vec::new(),
            condition: None,
            counts_from: None,
            delete_triggers: Vec::new(),
            deletes_rows: false,
            untimed: false,
            owns_rows: true,
            export_note: None,
        }
    }

    /// Add several alike, their names split by spaces.
    pub fn columns(mut self, names: &'static str, like: impl Into<Column>) -> Self {
        let like = like.into();
        self.columns
            .extend(names.split_whitespace().map(|name| Column {
                name,
                ..like.clone()
            }));
        self
    }

    /// `person` holds a second person's ID where `when` is true. Both can export the row,
    /// each without what is about the other, and a hold on either keeps it.
    ///
    /// Every exported column that is not [`Kind::Plain`] then says whom it is
    /// [about](Column::about_first).
    pub fn also(mut self, person: &'static str, when: &'static str) -> Self {
        self.also = Some(Also { person, when });
        self
    }

    pub fn condition(mut self, sql: &'static str) -> Self {
        self.condition = Some(sql);
        self
    }

    /// The column a [`Limit::After`] counts from.
    pub fn counts_from(mut self, column: &'static str) -> Self {
        self.counts_from = Some(column);
        self
    }

    /// The class's time limit does not reach these rows.
    pub fn untimed(mut self) -> Self {
        self.untimed = true;
        self
    }

    pub fn delete_trigger(mut self, name: &'static str) -> Self {
        self.delete_triggers.push(name);
        self
    }

    /// Delete these rows, although the class blanks its others.
    pub fn rows_deleted(mut self) -> Self {
        self.deletes_rows = true;
        self
    }

    /// These are columns of ours on a table whose rows another part owns.
    pub fn columns_only(mut self) -> Self {
        self.owns_rows = false;
        self
    }

    /// A short plain-words note shown, escaped, beside this table's file in an export's
    /// `index.html`.
    pub fn export_note(mut self, note: &'static str) -> Self {
        self.export_note = Some(note);
        self
    }
}

/// A column, or what several have in common. Make one from its [`Kind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: &'static str,
    pub kind: Kind,
    pub on_blank: Option<OnBlank>,
    pub exported: bool,
    /// Only on a table with a second person. The other one never sees it.
    pub about: Option<About>,
    /// The row this key points at is always the same person's.
    pub same_person: bool,
    /// The row this key points at is always in this class, although other classes
    /// share its table.
    pub same_class: bool,
}

/// What a [`OnDelete::Blank`] class does with a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnBlank {
    /// Set to null, or else to its default. JSON keeps its `Plain` keys.
    Cleared,
    /// The part has its own code for it.
    OwnCode,
    Stays,
}

/// What a column holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Unsorted,
    /// Leads to a person.
    Person,
    /// Is about a person.
    Personal,
    /// Text about themselves, or written for them.
    OwnText,
    /// JSON that is wholly the person's own writing, exported exactly as stored.
    ///
    /// Never use this for JSON that can hold someone else's words or details, a staff
    /// note, a secret, or a storage key: nothing inside is checked on export. A file
    /// named inside must have its own row and [`Kind::File`] column. The app's own
    /// validation on save is what makes it safe.
    OwnDocument,
    /// Text that may be about someone else. Never exported.
    OthersText,
    /// Personal, and never exported.
    Secret,
    /// A storage key.
    File {
        store: &'static str,
    },
    /// JSON with these keys. For a list, the keys of each item.
    Json(Vec<(&'static str, Kind)>),
    /// A link that empties when the row it points at goes, even under a hold.
    MayLose,
    Plain,
}

impl From<Kind> for Column {
    fn from(kind: Kind) -> Self {
        Self {
            name: "",
            kind,
            on_blank: None,
            exported: false,
            about: None,
            same_person: false,
            same_class: false,
        }
    }
}

impl Column {
    /// Does blanking its row change it?
    pub(crate) fn is_blanked(&self) -> bool {
        matches!(self.on_blank, Some(OnBlank::Cleared | OnBlank::OwnCode))
    }

    pub fn exported(mut self) -> Self {
        self.exported = true;
        self
    }

    /// It is about the person the table leads to.
    pub fn about_first(mut self) -> Self {
        self.about = Some(About::First);
        self
    }

    /// It is about the person [`Table::also`] names.
    pub fn about_second(mut self) -> Self {
        self.about = Some(About::Second);
        self
    }

    pub fn blanked(self) -> Self {
        self.on_blank(OnBlank::Cleared)
    }

    pub fn blanked_by_own_code(self) -> Self {
        self.on_blank(OnBlank::OwnCode)
    }

    /// It is personal, and stays on a blanked row on purpose.
    pub fn stays(self) -> Self {
        self.on_blank(OnBlank::Stays)
    }

    pub fn same_person(mut self) -> Self {
        self.same_person = true;
        self
    }

    pub fn same_class(mut self) -> Self {
        self.same_class = true;
        self
    }

    fn on_blank(mut self, on_blank: OnBlank) -> Self {
        self.on_blank = Some(on_blank);
        self
    }
}

/// So a column can be written as `Kind::Personal.exported().blanked()`.
impl Kind {
    pub fn exported(self) -> Column {
        Column::from(self).exported()
    }

    pub fn blanked(self) -> Column {
        Column::from(self).blanked()
    }

    pub fn blanked_by_own_code(self) -> Column {
        Column::from(self).blanked_by_own_code()
    }

    pub fn stays(self) -> Column {
        Column::from(self).stays()
    }

    pub fn same_person(self) -> Column {
        Column::from(self).same_person()
    }

    pub fn same_class(self) -> Column {
        Column::from(self).same_class()
    }
}
