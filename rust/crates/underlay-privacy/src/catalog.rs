//! What the database really has. Reads the catalogue, never a row.

use sqlx::{FromRow, PgConnection};

/// Every table and materialised view outside Postgres's own schemas. A partition
/// counts as the table it is part of.
macro_rules! from_tables {
    ($query:literal) => {
        concat!(
            "WITH rel AS (
                SELECT c.oid, coalesce(pg_partition_root(c.oid), c.oid) AS root, c.relkind
                FROM pg_catalog.pg_class c
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                WHERE c.relkind IN ('r', 'p', 'f', 'm')
                    AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
            ), named AS (
                SELECT rel.*, n.nspname || '.' || c.relname AS name
                FROM rel
                JOIN pg_catalog.pg_class c ON c.oid = rel.root
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            ) ",
            $query
        )
    };
}

const TABLES: &str =
    from_tables!("SELECT name, relkind = 'm' AS is_view FROM named WHERE oid = root ORDER BY name");

const COLUMNS: &str = from_tables!(
    "SELECT t.name AS table_name, a.attname::text AS name,
        NOT (a.attnotnull OR y.typnotnull) AS nullable,
        format_type(a.atttypid, NULL) AS type_name,
        CASE
            WHEN a.attgenerated <> '' THEN 'worked_out'
            WHEN a.attidentity <> ''
                OR pg_get_expr(d.adbin, d.adrelid) ~ '(gen_random_uuid|uuidv[47]|nextval)\\('
                THEN 'always_new'
            WHEN d.oid IS NOT NULL OR y.typdefault IS NOT NULL THEN 'fixed'
            ELSE 'none'
        END AS default_kind,
        coalesce(pg_get_expr(d.adbin, d.adrelid), y.typdefault) AS default_sql
    FROM named t
    JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid
    JOIN pg_catalog.pg_type y ON y.oid = a.atttypid
    LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
    WHERE t.oid = t.root AND t.relkind <> 'm' AND a.attnum > 0 AND NOT a.attisdropped
    ORDER BY t.name, a.attnum"
);

const FOREIGN_KEYS: &str = from_tables!(
    "SELECT DISTINCT t.name AS table_name, target.name AS target,
        c.confdeltype::text AS on_delete,
        ARRAY(
            SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY k (num, place)
            JOIN pg_catalog.pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.num
            ORDER BY k.place
        ) AS columns,
        ARRAY(
            SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY k (num, place)
            JOIN pg_catalog.pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.num
            ORDER BY k.place
        ) AS target_columns
    FROM named t
    JOIN pg_catalog.pg_constraint c ON c.conrelid = t.oid AND c.contype = 'f'
    JOIN named target ON target.oid = c.confrelid"
);

/// 8 is the bit for a trigger that runs on a delete, and 4 a rule that does.
const DELETE_TRIGGERS: &str = from_tables!(
    "SELECT t.name AS table_name, g.tgname::text AS name
    FROM named t
    JOIN pg_catalog.pg_trigger g ON g.tgrelid = t.oid
    WHERE NOT g.tgisinternal AND g.tgtype & 8 <> 0
    UNION
    SELECT t.name, r.rulename::text
    FROM named t
    JOIN pg_catalog.pg_rewrite r ON r.ev_class = t.oid AND r.ev_type = '4'"
);

/// `depends_on` has the columns in a condition or an expression too.
/// `indnullsnotdistinct` is read as JSON because Postgres 14 does not have it.
const UNIQUE_RULES: &str = from_tables!(
    "SELECT t.name AS table_name, i.indexrelid::regclass::text AS name,
        ARRAY(
            SELECT a.attname::text FROM pg_catalog.pg_attribute a
            WHERE a.attrelid = i.indrelid
                AND a.attnum = ANY ((i.indkey::int2[])[0:i.indnkeyatts - 1]) AND a.attnum > 0
        ) AS key,
        ARRAY(
            SELECT DISTINCT a.attname::text
            FROM pg_catalog.pg_attribute a
            LEFT JOIN pg_catalog.pg_depend d ON d.classid = 'pg_class'::regclass
                AND d.objid = i.indexrelid AND d.refclassid = 'pg_class'::regclass
                AND d.refobjid = a.attrelid AND d.refobjsubid = a.attnum
            WHERE a.attrelid = i.indrelid AND a.attnum > 0
                AND (
                    d.objid IS NOT NULL
                    OR a.attnum = ANY ((i.indkey::int2[])[0:i.indnkeyatts - 1])
                )
        ) AS depends_on,
        i.indpred IS NULL AND i.indexprs IS NULL AS is_plain,
        coalesce((to_jsonb(i) ->> 'indnullsnotdistinct')::boolean, FALSE) AS nulls_clash
    FROM named t
    JOIN pg_catalog.pg_index i ON i.indrelid = t.oid
    WHERE i.indisunique OR i.indisexclusion"
);

#[derive(Debug, FromRow)]
pub(crate) struct FoundTable {
    pub name: String,
    pub is_view: bool,
}

#[derive(Debug, FromRow)]
pub(crate) struct FoundColumn {
    pub table_name: String,
    pub name: String,
    pub nullable: bool,
    pub type_name: String,
    pub default_kind: String,
    /// As Postgres would write it.
    pub default_sql: Option<String>,
}

impl FoundColumn {
    /// May its default be another value the next time? Any call counts, and so does the time.
    pub fn default_changes(&self) -> bool {
        // Not what is inside quotes, or the size of a type, as in `''::varchar(10)`.
        let sql: String = { self.default_sql.as_deref().unwrap_or_default() }
            .split('\'')
            .step_by(2)
            .collect();
        let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '"';
        let calls = sql.match_indices('(').any(|(at, _)| {
            let before = &sql[..at];
            let is_size = { before.rsplit_once("::") }
                .is_some_and(|(_, of)| of.chars().all(|c| is_name(c) || c == ' ' || c == '.'));
            before.ends_with(is_name) && !is_size
        });
        let is_time = ["CURRENT_", "LOCALTIME"]
            .iter()
            .any(|word| sql.contains(word));
        calls || is_time || self.default_kind == "always_new"
    }
}

#[derive(Debug, FromRow)]
pub(crate) struct ForeignKey {
    pub table_name: String,
    pub target: String,
    pub on_delete: String,
    pub columns: Vec<String>,
    /// In the order of `columns`.
    pub target_columns: Vec<String>,
}

#[derive(Debug, FromRow)]
pub(crate) struct DeleteTrigger {
    pub table_name: String,
    pub name: String,
}

#[derive(Debug, FromRow)]
pub(crate) struct UniqueRule {
    pub table_name: String,
    pub name: String,
    pub key: Vec<String>,
    pub depends_on: Vec<String>,
    pub is_plain: bool,
    pub nulls_clash: bool,
}

pub(crate) struct Catalog {
    pub tables: Vec<FoundTable>,
    pub columns: Vec<FoundColumn>,
    pub foreign_keys: Vec<ForeignKey>,
    pub delete_triggers: Vec<DeleteTrigger>,
    pub unique_rules: Vec<UniqueRule>,
}

impl Catalog {
    pub async fn read(conn: &mut PgConnection) -> Result<Self, sqlx::Error> {
        Ok(Self {
            tables: sqlx::query_as(TABLES).fetch_all(&mut *conn).await?,
            columns: sqlx::query_as(COLUMNS).fetch_all(&mut *conn).await?,
            foreign_keys: sqlx::query_as(FOREIGN_KEYS).fetch_all(&mut *conn).await?,
            delete_triggers: sqlx::query_as(DELETE_TRIGGERS)
                .fetch_all(&mut *conn)
                .await?,
            unique_rules: sqlx::query_as(UNIQUE_RULES).fetch_all(conn).await?,
        })
    }

    pub fn columns_of<'a>(&'a self, table: &'a str) -> impl Iterator<Item = &'a FoundColumn> {
        self.columns.iter().filter(move |c| c.table_name == table)
    }

    pub fn has_column(&self, table: &str, column: &str) -> bool {
        self.type_of(table, column).is_some()
    }

    pub fn column(&self, table: &str, column: &str) -> Option<&FoundColumn> {
        self.columns
            .iter()
            .find(|found| found.table_name == table && found.name == column)
    }

    pub fn type_of<'a>(&'a self, table: &'a str, column: &str) -> Option<&'a str> {
        { self.columns_of(table) }
            .find(|found| found.name == column)
            .map(|found| found.type_name.as_str())
    }
}
