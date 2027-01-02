use std::fmt;

use sqlx::{FromRow, PgConnection};

const TEXT: &str = "text";
const UUID: &str = "uuid";
const INTEGER: &str = "integer";
const BIGINT: &str = "bigint";
const BOOLEAN: &str = "boolean";
const JSONB: &str = "jsonb";
const INET: &str = "inet";
const TIME: &str = "timestamp with time zone";

/// The one uniqueness rule on an address, as Postgres prints it.
const ADDRESS_RULE: &str = r#"btree (lower((email COLLATE "C")))"#;

/// Names step 1 renames, and what they became.
const OLD_NAMES: &[(&str, &str)] = &[
    ("credentials", "credential"),
    ("sessions", "session"),
    ("auth_state", "state"),
    ("verification_sessions", "verification_session"),
    ("login_attempts", "login_attempt"),
    ("security_alert_events", "security_alert_event"),
];

struct Table {
    name: &'static str,
    key: &'static str,
    /// Column, and the parent table whose rows it follows when deleted.
    parent: Option<(&'static str, &'static str)>,
    columns: &'static [Column],
    checks: &'static [Check],
    indexes: &'static [Index],
}

struct Column {
    name: &'static str,
    sql_type: &'static str,
    nullable: bool,
    default: Option<&'static str>,
}

enum Check {
    /// A list on one column. It may be stricter in other ways, such as length.
    Allows(&'static str, &'static [&'static str]),
    /// One exact rule, and the column to name when it is missing.
    Exact(&'static str, &'static str),
}

struct Index {
    column: &'static str,
    unique: bool,
    definition: &'static str,
}

const fn required(name: &'static str, sql_type: &'static str) -> Column {
    Column {
        name,
        sql_type,
        nullable: false,
        default: None,
    }
}

const fn defaulted(name: &'static str, sql_type: &'static str, default: &'static str) -> Column {
    Column {
        name,
        sql_type,
        nullable: false,
        default: Some(default),
    }
}

const fn optional(name: &'static str, sql_type: &'static str) -> Column {
    Column {
        name,
        sql_type,
        nullable: true,
        default: None,
    }
}

const fn index(column: &'static str, definition: &'static str) -> Index {
    Index {
        column,
        unique: false,
        definition,
    }
}

const fn unique(column: &'static str, definition: &'static str) -> Index {
    Index {
        column,
        unique: true,
        definition,
    }
}

const TABLES: &[Table] = &[
    Table {
        name: "users",
        key: "id",
        parent: None,
        columns: &[
            required("id", UUID),
            required("email", TEXT),
            defaulted("status", TEXT, "'active'::text"),
            optional("suspension_reason", TEXT),
            optional("email_verified_at", TIME),
            optional("provider_verified_email", TEXT),
            defaulted("failed_login_count", INTEGER, "0"),
            optional("lockout_until", TIME),
            optional("factor_setup_until", TIME),
            defaulted("security_version", INTEGER, "0"),
            // From migration `0007`.
            optional("last_active_at", TIME),
            defaulted("created_at", TIME, "now()"),
            defaulted("updated_at", TIME, "now()"),
        ],
        checks: &[Check::Allows("status", &["active", "suspended", "deleted"])],
        indexes: &[unique("email", ADDRESS_RULE)],
    },
    Table {
        name: "credential",
        key: "id",
        parent: Some(("user_id", "users")),
        columns: &[
            required("id", UUID),
            required("user_id", UUID),
            required("type", TEXT),
            required("secret_encrypted", TEXT),
            required("metadata", JSONB),
            defaulted("verified", BOOLEAN, "true"),
            optional("display_name", TEXT),
            defaulted("created_at", TIME, "now()"),
            defaulted("updated_at", TIME, "now()"),
            optional("last_used_at", TIME),
        ],
        checks: &[
            Check::Allows("type", &["password", "totp", "passkey", "oauth_google"]),
            Check::Exact(
                "metadata",
                "CHECK (((type <> 'passkey'::text) OR (COALESCE((metadata ->> 'credential_id'::text), ''::text) <> ''::text)))",
            ),
            Check::Exact(
                "metadata",
                "CHECK (((type <> 'oauth_google'::text) OR (COALESCE((metadata ->> 'google_user_id'::text), ''::text) <> ''::text)))",
            ),
        ],
        indexes: &[
            unique("user_id", "btree (user_id) WHERE (type = 'password'::text)"),
            unique("user_id", "btree (user_id) WHERE (type = 'totp'::text)"),
            unique("user_id", "btree (user_id) WHERE (type = 'oauth_google'::text)"),
            unique(
                "metadata",
                "btree (((metadata ->> 'credential_id'::text))) WHERE (type = 'passkey'::text)",
            ),
            unique(
                "metadata",
                "btree (((metadata ->> 'google_user_id'::text))) WHERE (type = 'oauth_google'::text)",
            ),
            index("user_id", "btree (user_id)"),
            index("type", "btree (type)"),
            // From migration `0005`.
            index(
                "secret_encrypted",
                r#"btree (((("substring"(secret_encrypted, '[$,]m=([0-9]{1,9})[$,]'::text))::bigint * ("substring"(secret_encrypted, '[$,]t=([0-9]{1,9})[$,]'::text))::bigint)) DESC NULLS LAST) WHERE ((type = 'password'::text) AND verified)"#,
            ),
        ],
    },
    Table {
        name: "totp_credential",
        key: "credential_id",
        parent: Some(("credential_id", "credential")),
        columns: &[
            required("credential_id", UUID),
            defaulted("last_counter", BIGINT, "0"),
            required("backup_code_hashes", JSONB),
        ],
        checks: &[],
        indexes: &[],
    },
    Table {
        name: "removed_credential",
        key: "id",
        parent: None,
        columns: &[
            defaulted("id", UUID, "gen_random_uuid()"),
            required("credential_id", UUID),
            required("user_id", UUID),
            required("type", TEXT),
            required("secret_encrypted", TEXT),
            required("metadata", JSONB),
            required("verified", BOOLEAN),
            optional("display_name", TEXT),
            required("added_at", TIME),
            optional("last_used_at", TIME),
            optional("last_counter", BIGINT),
            optional("backup_code_hashes", JSONB),
            defaulted("removed_at", TIME, "now()"),
            required("reason", TEXT),
        ],
        checks: &[
            Check::Allows("type", &["password", "totp", "passkey", "oauth_google"]),
            Check::Allows("reason", &["removed", "replaced", "reset", "closed"]),
            Check::Exact(
                "last_counter",
                "CHECK ((((last_counter IS NULL) = (backup_code_hashes IS NULL)) AND ((last_counter IS NULL) OR (type = 'totp'::text))))",
            ),
        ],
        indexes: &[
            index("user_id", "btree (user_id)"),
            index("credential_id", "btree (credential_id)"),
            index("removed_at", "btree (removed_at)"),
        ],
    },
    Table {
        name: "email_code",
        key: "id",
        parent: Some(("user_id", "users")),
        columns: &[
            defaulted("id", UUID, "gen_random_uuid()"),
            optional("user_id", UUID),
            required("email", TEXT),
            required("purpose", TEXT),
            optional("target_id", TEXT),
            required("code_hash", TEXT),
            optional("security_version", INTEGER),
            defaulted("attempts", INTEGER, "0"),
            defaulted("max_attempts", INTEGER, "5"),
            required("expires_at", TIME),
            optional("used_at", TIME),
            defaulted("created_at", TIME, "now()"),
        ],
        checks: &[Check::Exact(
            "security_version",
            "CHECK (((user_id IS NULL) = (security_version IS NULL)))",
        )],
        indexes: &[
            unique(
                "purpose",
                "btree (user_id, purpose) WHERE ((user_id IS NOT NULL) AND (used_at IS NULL) AND (purpose <> 'password_reset'::text))",
            ),
            index(
                "email",
                r#"btree (purpose, lower((email COLLATE "C"))) WHERE ((user_id IS NULL) AND (used_at IS NULL))"#,
            ),
            index("user_id", "btree (user_id) WHERE (user_id IS NOT NULL)"),
            index("expires_at", "btree (expires_at)"),
        ],
    },
    Table {
        name: "state",
        key: "id",
        parent: Some(("user_id", "users")),
        columns: &[
            required("id", UUID),
            optional("user_id", UUID),
            optional("session_id", UUID),
            optional("security_version", INTEGER),
            required("state_type", TEXT),
            required("state", JSONB),
            defaulted("created_at", TIME, "now()"),
            required("expires_at", TIME),
        ],
        checks: &[],
        indexes: &[
            index("user_id", "btree (user_id)"),
            index("expires_at", "btree (expires_at)"),
            index("state_type", "btree (state_type)"),
        ],
    },
    Table {
        name: "verification_session",
        key: "id",
        parent: Some(("user_id", "users")),
        columns: &[
            defaulted("id", UUID, "gen_random_uuid()"),
            required("user_id", UUID),
            optional("session_id", UUID),
            required("purpose", TEXT),
            optional("target_id", TEXT),
            required("method", TEXT),
            optional("verified_email", TEXT),
            optional("security_version", INTEGER),
            defaulted("created_at", TIME, "now()"),
            required("expires_at", TIME),
            optional("used_at", TIME),
        ],
        checks: &[],
        indexes: &[
            index(
                "purpose",
                "btree (user_id, purpose, expires_at) WHERE (used_at IS NULL)",
            ),
            index("user_id", "btree (user_id)"),
            index("expires_at", "btree (expires_at)"),
        ],
    },
    Table {
        name: "rate_limit_counters",
        key: "key",
        parent: None,
        columns: &[
            required("key", TEXT),
            defaulted("window_started_at", TIME, "now()"),
            defaulted("count", BIGINT, "0"),
        ],
        checks: &[],
        indexes: &[],
    },
    Table {
        name: "session",
        key: "id",
        parent: Some(("user_id", "users")),
        columns: &[
            required("id", UUID),
            required("user_id", UUID),
            required("roles", JSONB),
            required("is_active", BOOLEAN),
            defaulted("status", TEXT, "'active'::text"),
            optional("revocation_reason", TEXT),
            optional("revoked_at", TIME),
            required("access_token_fingerprint", TEXT),
            required("refresh_token_fingerprint", TEXT),
            required("refresh_token_id", UUID),
            required("refresh_token_version", INTEGER),
            required("access_token_expires_at", TIME),
            required("refresh_token_expires_at", TIME),
            optional("ip_address", TEXT),
            optional("user_agent", TEXT),
            defaulted("auth_methods", JSONB, "'[]'::jsonb"),
            optional("authenticated_at", TIME),
            optional("absolute_expires_at", TIME),
            optional("idle_timeout_secs", INTEGER),
            defaulted("device_kind", TEXT, "'personal'::text"),
            defaulted("created_at", TIME, "now()"),
            defaulted("updated_at", TIME, "now()"),
            defaulted("last_used_at", TIME, "now()"),
        ],
        checks: &[
            Check::Allows("status", &["active", "revoked", "expired"]),
            // From migration `0008`.
            Check::Exact(
                "is_active",
                "CHECK ((is_active = (status = 'active'::text)))",
            ),
        ],
        indexes: &[
            index("user_id", "btree (user_id)"),
            index("is_active", "btree (user_id, is_active)"),
            index("refresh_token_id", "btree (refresh_token_id)"),
            index("refresh_token_expires_at", "btree (refresh_token_expires_at)"),
        ],
    },
    Table {
        name: "login_attempt",
        key: "id",
        parent: Some(("user_id", "users")),
        columns: &[
            defaulted("id", UUID, "gen_random_uuid()"),
            optional("user_id", UUID),
            optional("ip_address", INET),
            defaulted("attempted_at", TIME, "now()"),
            defaulted("success", BOOLEAN, "false"),
            optional("failure_reason", TEXT),
        ],
        checks: &[],
        indexes: &[
            index("user_id", "btree (user_id, attempted_at DESC)"),
            index(
                "ip_address",
                "btree (ip_address, attempted_at DESC) WHERE (ip_address IS NOT NULL)",
            ),
            index("attempted_at", "btree (attempted_at)"),
        ],
    },
    Table {
        name: "security_alert_event",
        key: "id",
        parent: None,
        columns: &[
            defaulted("id", UUID, "gen_random_uuid()"),
            defaulted("created_at", TIME, "now()"),
            required("alert_type", TEXT),
            defaulted("scope_key", TEXT, "''::text"),
            optional("ip_address", INET),
            required("window_started_at", TIME),
            required("window_ended_at", TIME),
            defaulted("failed_attempts", BIGINT, "0"),
            defaulted("distinct_user_count", BIGINT, "0"),
            defaulted("lockout_count", BIGINT, "0"),
            defaulted("details", JSONB, "'{}'::jsonb"),
        ],
        checks: &[],
        indexes: &[
            index("created_at", "btree (created_at DESC)"),
            index("ip_address", "btree (alert_type, ip_address, created_at DESC)"),
            index("scope_key", "btree (alert_type, scope_key, created_at DESC)"),
        ],
    },
];

/// A column whose values are not listed in the database.
struct OpenColumn {
    table: &'static str,
    column: &'static str,
    /// Leave rules that also cover another column to the product.
    alone: bool,
}

const fn open(table: &'static str, column: &'static str, alone: bool) -> OpenColumn {
    OpenColumn {
        table,
        column,
        alone,
    }
}

/// The same list as section 7 of migration `0004`, without `session.is_active`, which
/// `0008` ties to the status.
const OPEN_COLUMNS: &[OpenColumn] = &[
    open("verification_session", "purpose", false),
    open("verification_session", "method", false),
    open("verification_session", "verified_email", false),
    open("email_code", "purpose", true),
    open("state", "state_type", true),
    open("users", "suspension_reason", true),
    open("session", "revocation_reason", true),
    open("login_attempt", "failure_reason", true),
    open("security_alert_event", "alert_type", true),
];

/// One thing wrong with the stored shapes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SchemaProblem {
    /// With its schema, such as `auth.session`.
    pub table: String,
    /// `None` when the whole table is wrong.
    pub column: Option<String>,
    pub problem: String,
}

impl fmt::Display for SchemaProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.column {
            Some(column) => write!(f, "{}.{}: {}", self.table, column, self.problem),
            None => write!(f, "{}: {}", self.table, self.problem),
        }
    }
}

/// Why [`check_schema`] did not pass.
#[derive(Debug)]
pub enum SchemaCheckError {
    /// Everything that is wrong, so it can be fixed in one go.
    Wrong(Vec<SchemaProblem>),
    /// The schema could not be read.
    Db(sqlx::Error),
}

impl fmt::Display for SchemaCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wrong(problems) => {
                write!(f, "auth schema does not match underlay-auth:")?;
                for problem in problems {
                    write!(f, "\n- {problem}")?;
                }
                Ok(())
            }
            Self::Db(error) => write!(f, "could not read the auth schema: {error}"),
        }
    }
}

impl std::error::Error for SchemaCheckError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Wrong(_) => None,
            Self::Db(error) => Some(error),
        }
    }
}

impl From<sqlx::Error> for SchemaCheckError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error)
    }
}

#[derive(FromRow)]
struct FoundColumn {
    table_name: String,
    name: String,
    sql_type: String,
    not_null: bool,
    default_value: Option<String>,
    filled_by_postgres: bool,
}

#[derive(FromRow)]
struct FoundConstraint {
    table_name: String,
    kind: String,
    columns: Vec<String>,
    definition: String,
    parent: Option<String>,
    cascades: bool,
}

#[derive(FromRow)]
struct FoundIndex {
    table_name: String,
    name: String,
    unique_rule: bool,
    primary_key: bool,
    valid: bool,
    keys: Vec<String>,
    definition: String,
}

struct Found {
    columns: Vec<FoundColumn>,
    constraints: Vec<FoundConstraint>,
    indexes: Vec<FoundIndex>,
}

/// Compare the `auth` tables with the stored shapes. Call it at start-up, after
/// migrations, and stop if it fails.
///
/// It only reads. Extra tables, plain indexes and length limits are allowed, and
/// so is a list of statuses with more values than Underlay's. An extra column is
/// too, if a row can be inserted without naming it.
///
/// # Errors
///
/// [`SchemaCheckError::Wrong`] lists every problem with its table and column.
pub async fn check_schema(conn: &mut PgConnection) -> Result<(), SchemaCheckError> {
    let found = Found {
        columns: sqlx::query_as(COLUMNS_SQL).fetch_all(&mut *conn).await?,
        constraints: sqlx::query_as(CONSTRAINTS_SQL)
            .fetch_all(&mut *conn)
            .await?,
        indexes: sqlx::query_as(INDEXES_SQL).fetch_all(&mut *conn).await?,
    };

    let mut problems = Vec::new();
    for (old, new) in OLD_NAMES {
        if found.has_table(old) {
            report(
                &mut problems,
                old,
                None,
                format!("old table name; migration 0004 renames it to auth.{new}"),
            );
        }
    }
    for table in TABLES {
        if found.has_table(table.name) {
            check_table(table, &found, &mut problems);
        } else {
            report(&mut problems, table.name, None, "table is missing");
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(SchemaCheckError::Wrong(problems))
    }
}

const COLUMNS_SQL: &str = r#"
    SELECT t.relname::text AS table_name,
           a.attname::text AS name,
           format_type(a.atttypid, a.atttypmod) AS sql_type,
           a.attnotnull AS not_null,
           pg_get_expr(d.adbin, d.adrelid) AS default_value,
           (a.attidentity <> '' OR a.attgenerated <> '') AS filled_by_postgres
    FROM pg_class AS t
    JOIN pg_namespace AS n ON n.oid = t.relnamespace
    JOIN pg_attribute AS a ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped
    LEFT JOIN pg_attrdef AS d ON d.adrelid = t.oid AND d.adnum = a.attnum
    WHERE n.nspname = 'auth' AND t.relkind IN ('r', 'p')
    ORDER BY t.relname, a.attnum
"#;

const CONSTRAINTS_SQL: &str = r#"
    SELECT t.relname::text AS table_name,
           c.contype::text AS kind,
           ARRAY(
               SELECT a.attname::text FROM pg_attribute AS a
               WHERE a.attrelid = t.oid AND a.attnum = ANY (c.conkey) ORDER BY a.attnum
           ) AS columns,
           pg_get_constraintdef(c.oid) AS definition,
           (SELECT pn.nspname || '.' || p.relname
            FROM pg_class AS p JOIN pg_namespace AS pn ON pn.oid = p.relnamespace
            WHERE p.oid = c.confrelid) AS parent,
           (c.confdeltype = 'c') AS cascades
    FROM pg_constraint AS c
    JOIN pg_class AS t ON t.oid = c.conrelid
    JOIN pg_namespace AS n ON n.oid = t.relnamespace
    WHERE n.nspname = 'auth' AND c.contype IN ('c', 'f')
    ORDER BY t.relname, c.conname
"#;

const INDEXES_SQL: &str = r#"
    SELECT t.relname::text AS table_name,
           x.relname::text AS name,
           (i.indisunique OR i.indisexclusion) AS unique_rule,
           i.indisprimary AS primary_key,
           i.indisvalid AS valid,
           ARRAY(
               SELECT pg_get_indexdef(i.indexrelid, k.n, FALSE)
               FROM generate_series(1, i.indnkeyatts) AS k (n) ORDER BY k.n
           ) AS keys,
           split_part(pg_get_indexdef(i.indexrelid), ' USING ', 2) AS definition
    FROM pg_index AS i
    JOIN pg_class AS t ON t.oid = i.indrelid
    JOIN pg_class AS x ON x.oid = i.indexrelid
    JOIN pg_namespace AS n ON n.oid = t.relnamespace
    WHERE n.nspname = 'auth'
    ORDER BY t.relname, x.relname
"#;

impl Found {
    fn has_table(&self, table: &str) -> bool {
        self.columns.iter().any(|column| column.table_name == table)
    }

    fn checks<'a>(&'a self, table: &'a str) -> impl Iterator<Item = &'a FoundConstraint> {
        self.constraints
            .iter()
            .filter(move |check| check.table_name == table && check.kind == "c")
    }

    fn indexes<'a>(&'a self, table: &'a str) -> impl Iterator<Item = &'a FoundIndex> {
        self.indexes
            .iter()
            .filter(move |index| index.table_name == table)
    }
}

impl FoundConstraint {
    /// A rule that quotes a value lists what is allowed. A length limit does not.
    fn lists_values(&self) -> bool {
        self.definition.contains('\'')
    }
}

fn report(
    problems: &mut Vec<SchemaProblem>,
    table: &str,
    column: Option<&str>,
    problem: impl Into<String>,
) {
    problems.push(SchemaProblem {
        table: format!("auth.{table}"),
        column: column.map(str::to_string),
        problem: problem.into(),
    });
}

/// Whether an index key uses `column`, on its own or in an expression.
fn names(key: &str, column: &str) -> bool {
    // Every second piece is inside quotes, such as a JSON key.
    key.split('\'')
        .step_by(2)
        .flat_map(|code| code.split(|c: char| !c.is_alphanumeric() && c != '_'))
        .any(|word| word == column)
}

fn check_table(table: &Table, found: &Found, problems: &mut Vec<SchemaProblem>) {
    check_columns(table, found, problems);
    check_keys(table, found, problems);
    check_checks(table, found, problems);
    check_indexes(table, found, problems);
}

fn check_columns(table: &Table, found: &Found, problems: &mut Vec<SchemaProblem>) {
    let mut wrong = |column: &str, problem: String| {
        report(problems, table.name, Some(column), problem);
    };

    for expected in table.columns {
        let Some(column) = found
            .columns
            .iter()
            .find(|column| column.table_name == table.name && column.name == expected.name)
        else {
            wrong(expected.name, "column is missing".to_string());
            continue;
        };

        if column.sql_type != expected.sql_type {
            wrong(
                expected.name,
                format!("type is {}, not {}", column.sql_type, expected.sql_type),
            );
        }
        if column.not_null && expected.nullable {
            wrong(expected.name, "must allow NULL".to_string());
        }
        if !column.not_null && !expected.nullable {
            wrong(expected.name, "must be NOT NULL".to_string());
        }
        match (expected.default, column.default_value.as_deref()) {
            (Some(default), None) => {
                wrong(
                    expected.name,
                    format!("has no default; it should be {default}"),
                );
            }
            (Some(default), Some(actual)) if !same_default(default, actual) => {
                wrong(expected.name, format!("default is {actual}, not {default}"));
            }
            // NULL means something in these columns, so nothing may fill them.
            (None, Some(actual)) if expected.nullable => {
                wrong(
                    expected.name,
                    format!("default is {actual}; it should have none"),
                );
            }
            _ => {}
        }
    }

    for column in &found.columns {
        let known = table.columns.iter().any(|known| known.name == column.name);
        if column.table_name == table.name
            && !known
            && column.not_null
            && column.default_value.is_none()
            && !column.filled_by_postgres
        {
            wrong(
                &column.name,
                "extra column must allow NULL or have a default".to_string(),
            );
        }
    }
}

fn same_default(expected: &str, actual: &str) -> bool {
    expected == actual || (expected == "now()" && actual == "CURRENT_TIMESTAMP")
}

fn check_keys(table: &Table, found: &Found, problems: &mut Vec<SchemaProblem>) {
    let key = format!("btree ({})", table.key);
    if !found
        .indexes(table.name)
        .any(|index| index.primary_key && index.definition == key)
    {
        report(
            problems,
            table.name,
            Some(table.key),
            "must be the primary key",
        );
    }

    let has_session = table
        .columns
        .iter()
        .any(|column| column.name == "session_id");
    let linked_session = found.constraints.iter().any(|link| {
        link.table_name == table.name
            && link.kind == "f"
            && link.columns.iter().any(|column| column == "session_id")
    });
    if has_session && linked_session {
        report(
            problems,
            table.name,
            Some("session_id"),
            "must have no foreign key",
        );
    }

    if let Some((column, parent)) = table.parent {
        let parent = format!("auth.{parent}");
        let linked = found.constraints.iter().any(|link| {
            link.table_name == table.name
                && link.kind == "f"
                && link.columns == [column]
                && link.parent.as_deref() == Some(parent.as_str())
                && link.cascades
        });
        if !linked {
            report(
                problems,
                table.name,
                Some(column),
                format!("needs a foreign key to {parent} with ON DELETE CASCADE"),
            );
        }
    }
}

fn check_checks(table: &Table, found: &Found, problems: &mut Vec<SchemaProblem>) {
    for expected in table.checks {
        match expected {
            Check::Allows(column, values) => {
                let lists: Vec<_> = found
                    .checks(table.name)
                    .filter(|check| check.columns == [*column] && check.lists_values())
                    .collect();
                if lists.is_empty() {
                    report(
                        problems,
                        table.name,
                        Some(column),
                        format!("needs a CHECK that lists {}", values.join(", ")),
                    );
                }
                for value in *values {
                    let quoted = format!("'{value}'");
                    if lists.iter().any(|list| !list.definition.contains(&quoted)) {
                        report(
                            problems,
                            table.name,
                            Some(column),
                            format!("a CHECK does not allow {value}"),
                        );
                    }
                }
            }
            Check::Exact(column, definition) => {
                if !found
                    .checks(table.name)
                    .any(|check| check.definition == *definition)
                {
                    report(
                        problems,
                        table.name,
                        Some(column),
                        format!("needs {definition}"),
                    );
                }
            }
        }
    }

    for check in found
        .checks(table.name)
        .filter(|check| check.lists_values())
    {
        let growing = OPEN_COLUMNS.iter().find(|open| {
            open.table == table.name
                && check.columns.iter().any(|column| column == open.column)
                && (!open.alone || check.columns.len() == 1)
        });
        if let Some(open) = growing {
            report(
                problems,
                table.name,
                Some(open.column),
                format!("values are checked in Rust; drop {}", check.definition),
            );
        }
    }
}

fn check_indexes(table: &Table, found: &Found, problems: &mut Vec<SchemaProblem>) {
    for expected in table.indexes {
        let present = found.indexes(table.name).any(|index| {
            index.valid
                && index.unique_rule == expected.unique
                && index.definition == expected.definition
        });
        if !present {
            let kind = if expected.unique {
                "unique index"
            } else {
                "index"
            };
            report(
                problems,
                table.name,
                Some(expected.column),
                format!("{kind} is missing: {}", expected.definition),
            );
        }
    }

    for index in found.indexes(table.name) {
        let expected = table
            .indexes
            .iter()
            .any(|known| known.unique && known.definition == index.definition);
        if !index.unique_rule || index.primary_key || expected {
            continue;
        }
        if table.name == "users" && index.keys.iter().any(|key| names(key, "email")) {
            report(
                problems,
                table.name,
                Some("email"),
                format!("{} is another uniqueness rule on the address", index.name),
            );
            continue;
        }
        // One that covers the primary key can never refuse a row.
        if index.keys.iter().any(|key| key == table.key) {
            continue;
        }
        // One that also covers a product column is the product's own rule.
        let shared: Vec<_> = index
            .keys
            .iter()
            .filter_map(|key| table.columns.iter().find(|column| names(key, column.name)))
            .collect();
        if shared.len() == index.keys.len() {
            report(
                problems,
                table.name,
                shared.first().map(|column| column.name),
                format!("{} is an extra uniqueness rule; drop it", index.name),
            );
        }
    }
}
