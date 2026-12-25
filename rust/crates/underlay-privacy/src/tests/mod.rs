//! Database tests are `#[ignore]`d by default because they need Postgres:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-privacy
//! ```

#[cfg(all(feature = "messages", feature = "payments"))]
mod after_backup;
mod bench;
mod blanking;
mod check;
#[cfg(all(feature = "messages", feature = "payments"))]
mod clearing;
mod database;
#[cfg(all(feature = "messages", feature = "payments"))]
mod deleting;
mod draft;
mod exports;
mod files;
#[cfg(all(feature = "messages", feature = "payments"))]
mod going_back;
mod holds;
mod log;
#[cfg(all(feature = "messages", feature = "payments"))]
mod meanwhile;
mod names;
#[cfg(all(feature = "messages", feature = "payments"))]
mod office;
mod parts;
#[cfg(all(feature = "messages", feature = "payments"))]
mod people;
mod refusals;
mod requests;
#[cfg(all(feature = "messages", feature = "payments"))]
mod shapes;
mod sign_in;
mod start;
#[cfg(all(feature = "messages", feature = "payments"))]
mod step5;
mod timed;
mod together;
mod two_people;

use sqlx::migrate::Migrator;
use sqlx::{PgConnection, PgPool};
use underlay_testing::{TestDatabase, TestDbServer};

use crate::{
    CanHold, Class, Export, Kind, LeadsTo, Limit, OnDelete, Period, Problem, Register, Table,
    Tables,
};

/// Both migrations of this crate.
const PRIVACY_SQL: &str = concat!(
    include_str!("../../migrations/0001_create_privacy_tables.sql"),
    include_str!("../../migrations/0002_add_door_times.sql"),
);

/// An empty database, without SQLx's own table.
async fn database(files: &[&str]) -> TestDatabase {
    let server = TestDbServer::new().await.expect("start Postgres");
    let db = server
        .create_database(&Migrator::with_migrations(Vec::new()))
        .await
        .expect("create the database");
    run(db.pool(), "DROP TABLE IF EXISTS public._sqlx_migrations").await;
    for sql in files {
        run(db.pool(), sql).await;
    }
    db
}

async fn run(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"));
}

/// What the check says, as `table.column: problem`.
async fn findings(conn: &mut PgConnection, register: &Register) -> Vec<(String, Problem)> {
    let findings = register.check(conn).await.unwrap();
    findings.into_iter().map(|f| (f.at, f.problem)).collect()
}

/// A class with every decision made: deleted, with no limit, and not held.
fn decided(name: &'static str, table: Table) -> Class {
    Class {
        tables: vec![table],
        on_delete: OnDelete::Delete,
        limit: Limit::None { why: "a test" },
        export: Export::Marked,
        hold: CanHold::No { why: "a test" },
        ..Class::unsorted(name)
    }
}

/// `table` with an `id` and the person it belongs to.
fn owned(table: &'static str) -> Table {
    Table::new(table, LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person)
}

fn register(classes: Vec<Class>) -> Register {
    Register::new(vec![Tables {
        part: "acme",
        classes,
        ..Tables::default()
    }])
}

/// Every part of Underlay on this branch.
fn underlay() -> Vec<Tables> {
    use crate::parts;
    let kept = Period::Days(30);
    vec![
        parts::sign_in(kept),
        parts::profile(),
        parts::messages(kept),
        parts::payments_with_subscriptions(),
        parts::jobs(kept),
        parts::events(kept),
        parts::errors(kept),
        parts::privacy(Period::Months(72)),
    ]
}

impl crate::Column {
    fn named(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }
}

impl Kind {
    fn named(self, name: &'static str) -> crate::Column {
        crate::Column::from(self).named(name)
    }
}
