//! Everything the check must catch, and what it must let through.

use underlay_testing::TestDatabase;

use super::{database, decided, findings, owned, register, run};
use crate::{
    CanHold, Class, Export, Kind, LeadsTo, Limit, OnDelete, Period, Problem, Register, Table,
    Tables,
};
use Problem::*;

struct Bench(TestDatabase);

impl Bench {
    async fn new() -> Self {
        Self(database(&[]).await)
    }

    /// Build `sql` in an empty `acme` schema and compare what the check says.
    async fn expect(&self, sql: &str, register: &Register, expected: &[(&str, Problem)]) {
        let sql = format!("DROP SCHEMA IF EXISTS acme CASCADE; CREATE SCHEMA acme; {sql}");
        run(self.0.pool(), &sql).await;
        let mut conn = self.0.pool().acquire().await.unwrap();
        // A test may have changed it since the last check.
        let register = Register {
            led_through: Default::default(),
            ..register.clone()
        };
        let found = findings(&mut conn, &register).await;
        let found: Vec<_> = found.iter().map(|(at, p)| (at.as_str(), *p)).collect();
        assert_eq!(found, expected, "{sql}");
    }

    async fn done(self) {
        self.0.cleanup().await.unwrap();
    }
}

const A: &str = "CREATE TABLE acme.a (id UUID PRIMARY KEY, person_id UUID);";

fn a() -> Class {
    decided("a", owned("acme.a"))
}

fn plain(name: &'static str, columns: &'static str) -> Table {
    Table::new(name, LeadsTo::Nobody).columns(columns, Kind::Plain)
}

fn parts(parts: Vec<(&'static str, Vec<Class>)>) -> Register {
    let parts = parts.into_iter().map(|(part, classes)| Tables {
        part,
        classes,
        ..Tables::default()
    });
    Register::new(parts.collect())
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn anything_not_listed_or_gone_is_named() {
    let bench = Bench::new().await;
    bench.expect(A, &register(vec![a()]), &[]).await;
    let more = "ALTER TABLE acme.a ADD COLUMN phone TEXT;
        CREATE TABLE acme.b (id UUID);
        CREATE MATERIALIZED VIEW acme.names AS SELECT * FROM acme.a;
        CREATE VIEW acme.not_stored AS SELECT * FROM acme.a;
        CREATE FUNCTION acme.f() RETURNS TRIGGER LANGUAGE plpgsql AS 'BEGIN RETURN OLD; END';
        CREATE TRIGGER copy_old AFTER DELETE ON acme.a FOR EACH ROW EXECUTE FUNCTION acme.f();
        CREATE TRIGGER not_on_delete AFTER UPDATE ON acme.a FOR EACH ROW EXECUTE FUNCTION acme.f();
        CREATE RULE keep AS ON DELETE TO acme.a DO INSTEAD NOTHING;";
    bench
        .expect(
            &format!("{A}{more}"),
            &register(vec![a()]),
            &[
                ("acme.a trigger copy_old", NotListed),
                ("acme.a trigger keep", NotListed),
                ("acme.a.phone", NotListed),
                ("acme.b", NotListed),
                ("acme.names", NotListed),
            ],
        )
        .await;

    let mut listed = a();
    listed.tables[0] = owned("acme.a")
        .columns("phone", Kind::Personal)
        .delete_trigger("copy_old")
        .delete_trigger("keep");
    listed.views.push("acme.names");
    let mut listed = register(vec![listed]);
    listed.parts[0].plain.push(plain("acme.b", "id"));
    bench.expect(&format!("{A}{more}"), &listed, &[]).await;
    bench
        .expect(
            A,
            &listed,
            &[
                ("acme.a trigger copy_old", Gone),
                ("acme.a trigger keep", Gone),
                ("acme.a.phone", Gone),
                ("acme.b", Gone),
                ("acme.names", Gone),
            ],
        )
        .await;

    // Columns a class only names must be there too.
    let mut wrong = a();
    wrong.tables[0].leads_to = LeadsTo::PersonOrAddress {
        person: "person_id",
        address: "email",
        written_at: "made_at",
    };
    wrong.tables[0].counts_from = Some("ended_at");
    let gone = [
        ("acme.a.email", Gone),
        ("acme.a.ended_at", Gone),
        ("acme.a.made_at", Gone),
    ];
    bench.expect(A, &register(vec![wrong]), &gone).await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_partition_counts_as_its_table_but_its_own_trigger_is_seen() {
    let bench = Bench::new().await;
    let sql = "CREATE TABLE acme.a (id UUID, person_id UUID) PARTITION BY HASH (id);
        CREATE TABLE acme.a_0 PARTITION OF acme.a FOR VALUES WITH (MODULUS 1, REMAINDER 0);";
    bench.expect(sql, &register(vec![a()]), &[]).await;
    let trigger =
        "CREATE FUNCTION acme.f() RETURNS TRIGGER LANGUAGE plpgsql AS 'BEGIN RETURN OLD; END';
        CREATE TRIGGER hidden AFTER DELETE ON acme.a_0 FOR EACH ROW EXECUTE FUNCTION acme.f();";
    let seen = [("acme.a trigger hidden", NotListed)];
    bench
        .expect(&format!("{sql}{trigger}"), &register(vec![a()]), &seen)
        .await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn every_rule_left_out_is_named() {
    let bench = Bench::new().await;
    let class = |change: fn(&mut Class)| {
        let mut class = a();
        change(&mut class);
        register(vec![class])
    };
    let undecided = [
        class(|c| c.on_delete = OnDelete::Unsorted),
        class(|c| c.on_delete = OnDelete::Keep { reason: " " }),
        class(|c| c.limit = Limit::Unsorted),
        class(|c| c.limit = Limit::None { why: "" }),
        class(|c| c.export = Export::Unsorted),
        class(|c| c.export = Export::LeftOut { why: "" }),
        class(|c| c.hold = CanHold::Unsorted),
        class(|c| c.hold = CanHold::No { why: "" }),
        // A kept class still needs a limit, or a reason for none.
        class(|c| {
            c.on_delete = OnDelete::Keep { reason: "law" };
            c.limit = Limit::Unsorted;
        }),
    ];
    for register in &undecided {
        bench.expect(A, register, &[("a", Undecided)]).await;
    }
    let table = [
        class(|c| c.tables[0].leads_to = LeadsTo::Unsorted),
        class(|c| c.limit = Limit::After(Period::Days(9))),
    ];
    for register in &table {
        bench.expect(A, register, &[("acme.a", Undecided)]).await;
    }
    let column = [
        class(|c| c.tables[0].columns[0].kind = Kind::Unsorted),
        class(|c| c.tables[0].columns[0].kind = Kind::Json(vec![("name", Kind::Unsorted)])),
        // Marked to be blanked in a class that blanks nothing.
        class(|c| c.tables[0].columns[0] = Kind::Plain.blanked().named("id")),
    ];
    for register in &column {
        bench.expect(A, register, &[("acme.a.id", Undecided)]).await;
    }
    // It goes with a row it does not point at.
    let mut lost = a();
    lost.name = "lost";
    lost.limit = Limit::WithRow("a");
    lost.tables[0] = owned("acme.lost");
    let with_lost = format!("{A} CREATE TABLE acme.lost (id UUID, person_id UUID);");
    let never = [("acme.lost", Undecided)];
    bench
        .expect(&with_lost, &register(vec![a(), lost]), &never)
        .await;
    let hidden = class(|c| {
        let file = Kind::File { store: "files" };
        c.tables[0].columns[0].kind = Kind::Json(vec![("photo", file)]);
    });
    bench.expect(A, &hidden, &[("acme.a.id", FileInJson)]).await;
    let nobody = class(|c| c.tables[0].leads_to = LeadsTo::Nobody);
    bench.expect(A, &nobody, &[("acme.a", LeadsToNobody)]).await;
    for kind in [Kind::Secret, Kind::OthersText] {
        let mut wrong = a();
        wrong.tables[0].columns[0] = kind.exported().named("id");
        let never = [("acme.a.id", NeverExported)];
        bench.expect(A, &register(vec![wrong]), &never).await;
    }

    let mut wrong = register(vec![]);
    wrong.parts[0].plain = vec![plain("acme.a", "id").columns("person_id", Kind::Person)];
    let personal = [("acme.a.person_id", PersonalInPlain)];
    bench.expect(A, &wrong, &personal).await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn own_document_follows_own_text_rules_in_check() {
    let bench = Bench::new().await;
    let sql = "CREATE TABLE acme.a (id UUID, person_id UUID, doc JSONB, extra JSONB);";
    let base = |doc: crate::Column, extra: crate::Column, on_delete: OnDelete| {
        let person = match on_delete {
            OnDelete::Blank => Kind::Person.stays(),
            _ => Kind::Person.into(),
        };
        let table = Table::new("acme.a", LeadsTo::Person("person_id"))
            .columns("id", Kind::Plain)
            .columns("person_id", person)
            .columns("doc", doc)
            .columns("extra", extra);
        let mut class = decided("a", table);
        class.on_delete = on_delete;
        register(vec![class])
    };
    let json_with_doc = Kind::Json(vec![("body", Kind::OwnDocument)]);
    for doc in [Kind::OwnDocument.exported(), Kind::OwnDocument.into()] {
        bench
            .expect(
                sql,
                &base(doc, json_with_doc.clone().exported(), OnDelete::Delete),
                &[],
            )
            .await;
    }
    // Plain table refuses OwnDocument as personal.
    let mut wrong = register(vec![]);
    wrong.parts[0].plain =
        vec![plain("acme.a", "id person_id extra").columns("doc", Kind::OwnDocument)];
    bench
        .expect(sql, &wrong, &[("acme.a.doc", PersonalInPlain)])
        .await;
    // Blank class requires a decision and a nullable/defaulted column, like OwnText.
    bench
        .expect(
            sql,
            &base(
                Kind::OwnDocument.exported(),
                json_with_doc.clone().blanked(),
                OnDelete::Blank,
            ),
            &[("acme.a.doc", Undecided)],
        )
        .await;
    for doc in [Kind::OwnDocument.blanked(), Kind::OwnDocument.stays()] {
        bench
            .expect(
                sql,
                &base(doc, json_with_doc.clone().blanked(), OnDelete::Blank),
                &[],
            )
            .await;
    }
    let not_null =
        "CREATE TABLE acme.a (id UUID, person_id UUID, doc JSONB NOT NULL, extra JSONB);";
    bench
        .expect(
            not_null,
            &base(
                Kind::OwnDocument.blanked(),
                json_with_doc.clone().blanked(),
                OnDelete::Blank,
            ),
            &[("acme.a.doc", BlankHasNoValue)],
        )
        .await;
    // Plain `json` (not only `jsonb`) accepts exported OwnDocument too.
    let plain_json = "CREATE TABLE acme.a (id UUID, person_id UUID, doc JSON, extra JSON);";
    bench
        .expect(
            plain_json,
            &base(
                Kind::OwnDocument.exported(),
                json_with_doc.clone().exported(),
                OnDelete::Delete,
            ),
            &[],
        )
        .await;
    // OwnDocument beside File or Unsorted inside Json does not hide them.
    let with_file = Kind::Json(vec![
        ("body", Kind::OwnDocument),
        ("photo", Kind::File { store: "files" }),
    ]);
    bench
        .expect(
            sql,
            &base(
                Kind::OwnDocument.exported(),
                with_file.exported(),
                OnDelete::Delete,
            ),
            &[("acme.a.extra", FileInJson)],
        )
        .await;
    let with_unsorted = Kind::Json(vec![("body", Kind::OwnDocument), ("other", Kind::Unsorted)]);
    bench
        .expect(
            sql,
            &base(
                Kind::OwnDocument.exported(),
                with_unsorted.exported(),
                OnDelete::Delete,
            ),
            &[("acme.a.extra", Undecided)],
        )
        .await;
    // Exported OwnDocument on a two-person table must say whom it is about.
    let two_sql =
        "CREATE TABLE acme.a (id UUID, person_id UUID, second_id UUID, doc JSONB, extra JSONB);";
    let two = |doc: crate::Column| {
        let table = Table::new("acme.a", LeadsTo::Person("person_id"))
            .also("second_id", "TRUE")
            .columns("id", Kind::Plain)
            .columns("person_id second_id", Kind::Person.stays())
            .columns("doc", doc)
            .columns("extra", Kind::Plain);
        let mut class = decided("a", table);
        class.on_delete = OnDelete::Blank;
        register(vec![class])
    };
    bench
        .expect(
            two_sql,
            &two(Kind::OwnDocument.exported().blanked()),
            &[("acme.a.doc", Undecided)],
        )
        .await;
    bench
        .expect(
            two_sql,
            &two(Kind::OwnDocument.exported().blanked().about_first()),
            &[],
        )
        .await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_personal_column_nobody_blanked_is_named() {
    let bench = Bench::new().await;
    let sql = "CREATE TABLE acme.a (id UUID, person_id UUID, phone TEXT);";
    let class = |phone| {
        let table = Table::new("acme.a", LeadsTo::Person("person_id"))
            .columns("id", Kind::Plain)
            .columns("person_id", Kind::Person.stays())
            .columns("phone", phone);
        let mut class = decided("a", table);
        class.on_delete = OnDelete::Blank;
        register(vec![class])
    };
    let forgotten = class(Kind::Personal.exported());
    bench
        .expect(sql, &forgotten, &[("acme.a.phone", Undecided)])
        .await;
    for phone in [Kind::Personal.blanked(), Kind::Personal.stays()] {
        bench.expect(sql, &class(phone), &[]).await;
    }
    bench.done().await;
}

/// `acme.a` as a blanked class whose `value` column is marked as `value` says.
fn blanked(value: crate::Column) -> Register {
    blanked_with(Kind::Person.stays(), value)
}

fn blanked_with(person: crate::Column, value: crate::Column) -> Register {
    let table = Table::new("acme.a", LeadsTo::Person("person_id"))
        .columns("id centre", Kind::Plain)
        .columns("person_id", person)
        .columns("value", value);
    let mut class = decided("a", table);
    class.on_delete = OnDelete::Blank;
    register(vec![class])
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_column_that_cannot_be_blanked_is_named() {
    let bench = Bench::new().await;
    let sql = |value: &str| {
        format!(
            "CREATE DOMAIN acme.needed AS TEXT NOT NULL;
             CREATE TABLE acme.a (id UUID PRIMARY KEY, centre TEXT, person_id UUID, value {value});"
        )
    };
    let mark = Kind::Personal.blanked();
    let no_value = [("acme.a.value", BlankHasNoValue)];
    for value in [
        "TEXT NOT NULL",
        "acme.needed",
        "TEXT GENERATED ALWAYS AS (centre || 'x') STORED",
        // Nobody could tell a late value from a cleared one.
        "UUID NOT NULL DEFAULT gen_random_uuid()",
        "TEXT NOT NULL DEFAULT md5(random()::text)",
        "TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP",
        "BIGINT GENERATED ALWAYS AS IDENTITY",
        "TIMESTAMPTZ NOT NULL DEFAULT 'now'::text::timestamptz",
        "TEXT NOT NULL DEFAULT SESSION_USER",
    ] {
        let sql = sql(value);
        bench.expect(&sql, &blanked(mark.clone()), &no_value).await;
        let own = blanked(Kind::Personal.blanked_by_own_code());
        bench.expect(&sql, &own, &[]).await;
    }
    for value in [
        "TEXT",
        "TEXT NOT NULL DEFAULT ''",
        "TEXT NOT NULL DEFAULT '(none)'",
        "VARCHAR(20) NOT NULL DEFAULT ''::varchar(20)",
        "TIMESTAMPTZ NOT NULL DEFAULT to_timestamp(0)",
        "TEXT NOT NULL DEFAULT lower('X' || 'now()')",
    ] {
        bench.expect(&sql(value), &blanked(mark.clone()), &[]).await;
    }
    // Blanked JSON keeps an object, so it needs neither.
    let json = crate::Column::from(Kind::Json(vec![("size", Kind::Plain)])).blanked();
    let json = blanked(json);
    bench.expect(&sql("JSONB NOT NULL"), &json, &[]).await;
    let new = "JSONB NOT NULL DEFAULT jsonb_build_object('at', now())";
    bench.expect(&sql(new), &json, &no_value).await;

    // The row still leads to the second person.
    let with_second = |about: fn(crate::Column) -> crate::Column| {
        let table = Table::new("acme.a", LeadsTo::Person("person_id"))
            .also("second_id", "TRUE")
            .columns("id centre", Kind::Plain)
            .columns("person_id", Kind::Person.blanked())
            .columns("second_id", Kind::Person.stays())
            .columns("value", about(Kind::Personal.blanked()));
        let mut class = decided("a", table);
        class.on_delete = OnDelete::Blank;
        register(vec![class])
    };
    let sql = sql("TEXT NOT NULL DEFAULT md5(random()::text)")
        + "ALTER TABLE acme.a ADD COLUMN second_id UUID;";
    let theirs = with_second(crate::Column::about_second);
    bench.expect(&sql, &theirs, &no_value).await;
    // The first person's own ID may be new each time too: it ends what leads to them.
    let firsts = with_second(crate::Column::about_first);
    let sql = sql.replace(
        "person_id UUID",
        "person_id UUID NOT NULL DEFAULT gen_random_uuid()",
    );
    bench.expect(&sql, &firsts, &[]).await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_unique_rule_two_blanked_rows_would_break_is_named() {
    let bench = Bench::new().await;
    let sql = |value: &str, rule: &str| {
        format!(
            "CREATE TABLE acme.a (id UUID PRIMARY KEY, centre TEXT, person_id UUID, value {value});
             {rule};"
        )
    };
    let unique = |on: &str| format!("CREATE UNIQUE INDEX one ON acme.a {on}");
    let empty = "TEXT NOT NULL DEFAULT ''";
    let register = blanked(Kind::Personal.blanked());
    let clash = [("acme.a rule acme.one", BlankedTwiceClashes)];
    for (value, on) in [
        (empty, "(value)"),
        // Two people at one centre.
        (empty, "(centre, value)"),
        (empty, "(lower(value))"),
        ("TEXT", "(value) NULLS NOT DISTINCT"),
        ("TEXT", "(coalesce(value, ''))"),
        // Blanking brings both rows under the rule.
        ("TEXT", "(centre) WHERE value IS NULL"),
    ] {
        let sql = sql(value, &unique(on));
        bench.expect(&sql, &register, &clash).await;
        let own = blanked(Kind::Personal.blanked_by_own_code());
        bench.expect(&sql, &own, &[]).await;
    }
    for (value, on) in [
        ("TEXT", "(value)"),
        ("TEXT", "(centre, value)"),
        (empty, "(id, value)"),
        (empty, "(centre)"),
    ] {
        bench.expect(&sql(value, &unique(on)), &register, &[]).await;
    }
    // Always new, so no two are alike. A row that names nobody any more may have it.
    let new = "UUID NOT NULL DEFAULT gen_random_uuid()";
    let mark = Kind::Personal.blanked();
    let nameless = blanked_with(Kind::Person.blanked(), mark);
    bench
        .expect(&sql(new, &unique("(value)")), &nameless, &[])
        .await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_order_that_loops_or_names_nothing_is_named() {
    let bench = Bench::new().await;
    let sql = format!(
        "{A} CREATE TABLE acme.b (id UUID, person_id UUID);
         CREATE TABLE acme.c (id UUID, person_id UUID);"
    );
    let three = |change: fn(&mut [Class])| {
        let mut classes = vec![
            a(),
            decided("b", owned("acme.b")),
            decided("c", owned("acme.c")),
        ];
        change(&mut classes);
        register(classes)
    };
    let fine = three(|c| {
        c[0].after = vec!["b", "c"];
        c[1].after = vec!["c"];
        c[1].limit = Limit::WithRow("a");
        c[1].tables[0].leads_to = LeadsTo::Row {
            key: "person_id",
            table: "acme.a",
        };
    });
    bench.expect(&sql, &fine, &[]).await;
    let itself = three(|c| c[0].after = vec!["a"]);
    bench.expect(&sql, &itself, &[("a", OrderLoops)]).await;
    let round = three(|c| {
        c[0].after = vec!["b"];
        c[1].after = vec!["c"];
        c[2].after = vec!["a"];
    });
    let loops = [("a", OrderLoops), ("b", OrderLoops), ("c", OrderLoops)];
    bench.expect(&sql, &round, &loops).await;
    let never = three(|c| {
        c[0].limit = Limit::WithRow("b");
        c[1].limit = Limit::WithRow("a");
        c[2].limit = Limit::WithRow("a");
    });
    // And the third points at nothing in the class it goes with.
    let with_third = [loops[0], ("acme.c", Undecided), loops[1]];
    bench.expect(&sql, &never, &with_third).await;

    let unknown = three(|c| {
        c[0].after = vec!["x"];
        c[1].limit = Limit::WithRow("y");
    })
    .renamed("z", "a");
    let names = [
        ("x", UnknownClass),
        ("y", UnknownClass),
        ("z", UnknownClass),
    ];
    bench.expect(&sql, &unknown, &names).await;
    // Rows that hang on each other lead to nobody.
    let circle = three(|c| {
        c[0].tables[0].leads_to = LeadsTo::Row {
            key: "id",
            table: "acme.b",
        };
        c[1].tables[0].leads_to = LeadsTo::Row {
            key: "id",
            table: "acme.a",
        };
    });
    let nobody = [("acme.a", LeadsToNobody), ("acme.b", LeadsToNobody)];
    bench.expect(&sql, &circle, &nobody).await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn two_owners_of_a_table_column_or_name_are_named() {
    let bench = Bench::new().await;
    let sql = "CREATE TABLE acme.a (id UUID PRIMARY KEY, person_id UUID, theme TEXT);";
    let base = || decided("a", owned("acme.a"));
    let theme = || Table::new("acme.a", LeadsTo::Person("id")).columns("theme", Kind::Personal);
    let with_joined = |classes: Vec<Class>, joined: Table| {
        let mut register = parts(vec![("owner", classes), ("acme", vec![])]);
        register.parts[1].joined.push(joined);
        register
    };

    // Joining a row that is deleted.
    let joined = with_joined(vec![base()], theme());
    bench.expect(sql, &joined, &[]).await;
    let mut full = base();
    full.tables[0] = owned("acme.a").columns("theme", Kind::Personal);
    let twice = with_joined(vec![full.clone()], theme());
    bench
        .expect(sql, &twice, &[("acme.a.theme", TwoOwners)])
        .await;

    // Two parts, or two classes with no condition.
    let mut other = full.clone();
    other.name = "b";
    let two_parts = parts(vec![
        ("one", vec![full.clone()]),
        ("two", vec![other.clone()]),
    ]);
    bench
        .expect(sql, &two_parts, &[("acme.a", TwoOwners)])
        .await;
    let one_part = |first: Option<&'static str>, second: Option<&'static str>| {
        let (mut one, mut two) = (full.clone(), other.clone());
        one.tables[0].condition = first;
        two.tables[0].condition = second;
        register(vec![one, two])
    };
    let half = one_part(Some("theme IS NULL"), None);
    bench.expect(sql, &half, &[("acme.a", TwoOwners)]).await;
    let split = one_part(Some("theme IS NULL"), Some("theme IS NOT NULL"));
    bench.expect(sql, &split, &[]).await;
    // Each class sharing a table lists all of it.
    let mut short = one_part(Some("theme IS NULL"), Some("theme IS NOT NULL"));
    short.parts[0].classes[1].tables[0].columns.pop();
    bench
        .expect(sql, &short, &[("acme.a.theme", NotListed)])
        .await;

    // One name for two classes.
    let mut same = full.clone();
    same.tables = vec![];
    let same = register(vec![full.clone(), same]);
    bench.expect(sql, &same, &[("a", TwoOwners)]).await;

    let mut views = full.clone();
    views.views = vec!["acme.names", "acme.names"];
    let sql_with_view = format!("{sql} CREATE MATERIALIZED VIEW acme.names AS SELECT 1 AS one;");
    let twice = [("acme.names", TwoOwners)];
    bench
        .expect(&sql_with_view, &register(vec![views]), &twice)
        .await;

    // Our columns on a row the owner blanks are a class of our own.
    let mut kept = base();
    kept.on_delete = OnDelete::Blank;
    kept.tables[0].columns[1].on_blank = Some(crate::OnBlank::Cleared);
    let ours = |mark: crate::Column| {
        let table = Table::new("acme.a", LeadsTo::Person("id"))
            .columns("theme", mark)
            .columns_only();
        let mut class = decided("theme", table);
        class.on_delete = OnDelete::Blank;
        class
    };
    let mark = Kind::Personal.blanked();
    let own = parts(vec![
        ("owner", vec![kept.clone()]),
        ("acme", vec![ours(mark.clone())]),
    ]);
    bench.expect(sql, &own, &[]).await;
    // Whose our column is goes with the owner's person, who may be another.
    let mut other_way = own.clone();
    other_way.parts[0].classes[0].tables[0].leads_to = LeadsTo::Person("id");
    other_way.parts[1].classes[0].tables[0].leads_to = LeadsTo::Person("person_id");
    bench
        .expect(sql, &other_way, &[("acme.a.person_id", TakesAnothersWay)])
        .await;
    let wrong_place = [("acme.a", WrongPlace)];
    let joined = with_joined(vec![kept.clone()], theme());
    let mut expected = wrong_place.to_vec();
    expected.push(("acme.a.theme", Undecided));
    bench.expect(sql, &joined, &expected).await;
    // If the row goes by time, a hold on our column is only seen if its class asks.
    let by_time = |hold| {
        let mut owner = kept.clone();
        owner.limit = Limit::After(Period::Days(9));
        owner.tables[0].counts_from = Some("id");
        owner.hold = hold;
        let mut held = ours(mark.clone());
        held.hold = CanHold::Yes;
        parts(vec![("owner", vec![owner]), ("acme", vec![held])])
    };
    let not_shared = [("acme.a", KeyHoldNotShared)];
    let never_asks = by_time(CanHold::No { why: "a test" });
    bench.expect(sql, &never_asks, &not_shared).await;
    bench.expect(sql, &by_time(CanHold::Yes), &[]).await;
    // A kept row stays too, so a column of ours cannot go with it.
    let mut by_law = base();
    by_law.on_delete = OnDelete::Keep { reason: "law" };
    let joined = with_joined(vec![by_law.clone()], theme());
    bench.expect(sql, &joined, &wrong_place).await;
    let own = parts(vec![
        ("owner", vec![by_law]),
        ("acme", vec![ours(mark.clone())]),
    ]);
    bench.expect(sql, &own, &[]).await;
    // And the other way round, or if we would delete the owner's row.
    let own = parts(vec![
        ("owner", vec![base()]),
        ("acme", vec![ours(mark.clone())]),
    ]);
    bench.expect(sql, &own, &wrong_place).await;
    let mut deletes = ours(Kind::Personal.into());
    deletes.on_delete = OnDelete::Delete;
    let own = parts(vec![("owner", vec![kept.clone()]), ("acme", vec![deletes])]);
    bench.expect(sql, &own, &wrong_place).await;
    let mut both = kept.clone();
    both.tables[0] = both.tables[0].clone().columns("theme", mark.clone());
    let own = parts(vec![
        ("owner", vec![both]),
        ("acme", vec![ours(mark.clone())]),
    ]);
    bench
        .expect(sql, &own, &[("acme.a.theme", TwoOwners)])
        .await;

    let nobody = parts(vec![("acme", vec![ours(mark)])]);
    bench.expect(sql, &nobody, &[("acme.a", NoOwner)]).await;
    let nobody = with_joined(vec![], theme());
    let unowned = [("acme.a", NotListed), ("acme.a", NoOwner)];
    bench.expect(sql, &nobody, &unowned).await;
    bench.done().await;
}

/// `acme.a` points at `acme.b`. Both are deleted, one person's, in order, and
/// neither can be held.
fn key(change: impl Fn(&mut Class, &mut Class)) -> Register {
    let pointer = Table::new("acme.a", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person)
        .columns("b_id", Kind::Plain.same_person());
    let mut from = decided("a", pointer);
    let mut to = decided("b", owned("acme.b"));
    to.after = vec!["a"];
    change(&mut from, &mut to);
    register(vec![from, to])
}

fn key_sql(on_delete: &str) -> String {
    format!(
        "CREATE TABLE acme.b (id UUID PRIMARY KEY, person_id UUID);
         CREATE TABLE acme.a (id UUID PRIMARY KEY, person_id UUID,
             b_id UUID REFERENCES acme.b (id) {on_delete});"
    )
}

fn only_blanked(class: &mut Class) {
    class.on_delete = OnDelete::Blank;
    class.tables[0].columns[1].on_blank = Some(crate::OnBlank::Cleared);
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_key_that_deletes_or_edits_a_row_is_refused() {
    let bench = Bench::new().await;
    let (cascade, set_null) = (key_sql("ON DELETE CASCADE"), key_sql("ON DELETE SET NULL"));
    let set_default = key_sql("ON DELETE SET DEFAULT");
    let deletes = [("acme.a.b_id", KeyDeletesRows)];
    let changes = [("acme.a.b_id", KeyChangesRows)];
    let as_is = key(|_, _| {});
    let may_lose = key(|a, _| a.tables[0].columns[2] = Kind::MayLose.named("b_id"));
    bench.expect(&cascade, &as_is, &deletes).await;
    bench.expect(&cascade, &may_lose, &deletes).await;
    bench.expect(&set_null, &as_is, &changes).await;
    bench.expect(&set_default, &as_is, &changes).await;
    bench.expect(&set_null, &may_lose, &[]).await;

    // Hanging on the row makes it the same person's, but a cascade still would
    // not ask about a hold.
    let hangs = |class: &mut Class| {
        class.tables[0].leads_to = LeadsTo::Row {
            key: "b_id",
            table: "acme.b",
        };
    };
    bench
        .expect(&cascade, &key(|a, _| hangs(a)), &deletes)
        .await;
    // Once the key is empty, nobody could say whose the row is.
    let lost = key(|a, _| {
        hangs(a);
        a.tables[0].columns[2] = Kind::MayLose.named("b_id");
    });
    let nobodys = [("acme.a.b_id", LeadsToNobody)];
    bench.expect(&set_null, &lost, &nobodys).await;
    // The same inside one class, unless the row has no date of its own and goes along.
    let inside = |date: Option<&'static str>| {
        let mut all = key(|a, b| {
            hangs(a);
            b.after.clear();
            b.limit = Limit::After(Period::Days(30));
            b.tables[0].counts_from = Some("id");
        });
        let mut memo = all.parts[0].classes.remove(0).tables.remove(0);
        memo.counts_from = date;
        all.parts[0].classes[0].tables.push(memo);
        all
    };
    bench.expect(&set_null, &inside(Some("id")), &nobodys).await;
    bench.expect(&set_null, &inside(None), &[]).await;
    // Another class's columns on that row go with the row.
    let mut shared = inside(None);
    only_blanked(&mut shared.parts[0].classes[0]);
    shared.parts[0].classes[0].tables[1].columns[1].on_blank = Some(crate::OnBlank::Cleared);
    let row = shared.parts[0].classes[0].tables[1].leads_to;
    let note = Table::new("acme.a", row).columns("note", Kind::Personal);
    let mut note = decided("note", note.columns_only());
    note.limit = Limit::WithRow("b");
    note.on_delete = OnDelete::Blank;
    note.tables[0].columns[0].on_blank = Some(crate::OnBlank::Cleared);
    shared.parts[0].classes[0].after = vec!["note"];
    shared.parts[0].classes.push(note);
    let noted = format!("{set_null} ALTER TABLE acme.a ADD note TEXT");
    bench.expect(&noted, &shared, &[]).await;
    // What is only ever blanked empties no key.
    let blanked = key(|a, b| {
        hangs(a);
        only_blanked(b);
    });
    bench.expect(&set_null, &blanked, &[]).await;
    // One that is only ever blanked never triggers it.
    let account = key(|_, b| only_blanked(b));
    bench.expect(&cascade, &account, &[]).await;
    bench.expect(&set_null, &account, &[]).await;
    // Blanked now and deleted by time is not "only ever".
    let timed = key(|_, b| {
        only_blanked(b);
        b.limit = Limit::After(Period::Months(72));
        b.tables[0].counts_from = Some("id");
    });
    bench.expect(&cascade, &timed, &deletes).await;

    // A table in no class can lose rows without asking too.
    let mut to_plain = key(|_, _| {});
    to_plain.parts[0].classes.pop();
    to_plain.parts[0]
        .plain
        .push(plain("acme.b", "id person_id"));
    bench.expect(&cascade, &to_plain, &deletes).await;
    bench.expect(&set_null, &to_plain, &changes).await;
    bench.expect(&key_sql(""), &to_plain, &[]).await;
    // And a plain row that points at a person's row is not plain.
    let mut from_plain = key(|_, _| {});
    from_plain.parts[0].classes.remove(0);
    from_plain.parts[0].classes[0].after.clear();
    from_plain.parts[0]
        .plain
        .push(plain("acme.a", "id person_id b_id"));
    let personal = [("acme.a.b_id", PersonalInPlain)];
    bench.expect(&key_sql(""), &from_plain, &personal).await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_key_that_would_block_a_deletion_is_refused() {
    let bench = Bench::new().await;
    let sql = key_sql("ON DELETE RESTRICT");
    let at = "acme.a.b_id";
    bench.expect(&sql, &key(|_, _| {}), &[]).await;
    bench.expect(&key_sql(""), &key(|_, _| {}), &[]).await;

    let kept = key(|a, _| a.on_delete = OnDelete::Keep { reason: "law" });
    bench.expect(&sql, &kept, &[(at, KeyBlocksForEver)]).await;
    let blanks_key = |mark: Option<crate::OnBlank>| {
        key(move |a, _| {
            only_blanked(a);
            a.tables[0].columns[2].on_blank = mark;
        })
    };
    let stays = blanks_key(None);
    bench.expect(&sql, &stays, &[(at, KeyBlocksForEver)]).await;
    let clears = blanks_key(Some(crate::OnBlank::Cleared));
    bench.expect(&sql, &clears, &[]).await;

    let unordered = key(|_, b| b.after.clear());
    bench.expect(&sql, &unordered, &[(at, KeyOutOfOrder)]).await;

    let reply = |a: &mut Class| a.tables[0].columns[2].same_person = false;
    let someone_else = key(|a, _| reply(a));
    bench
        .expect(&sql, &someone_else, &[(at, KeyToOtherPerson)])
        .await;
    let hangs = key(|a, _| {
        reply(a);
        a.tables[0].leads_to = LeadsTo::Row {
            key: "b_id",
            table: "acme.b",
        };
    });
    bench.expect(&sql, &hangs, &[]).await;
    // A row that is blanked now, and deleted by time, blocks nobody's request.
    let timed = key(|a, b| {
        reply(a);
        only_blanked(b);
        b.limit = Limit::After(Period::Months(72));
        b.tables[0].counts_from = Some("id");
    });
    bench.expect(&sql, &timed, &[]).await;

    let one_held = key(|a, _| a.hold = CanHold::Yes);
    bench
        .expect(&sql, &one_held, &[(at, KeyHoldNotShared)])
        .await;
    let both_held = key(|a, b| {
        a.hold = CanHold::Yes;
        b.hold = CanHold::Yes;
    });
    bench.expect(&sql, &both_held, &[]).await;
    bench
        .expect(&sql, &key(|_, b| b.hold = CanHold::Yes), &[])
        .await;

    // Deleted by time alone, it still cannot go while a kept row points at it.
    let kept_by_time = key(|a, b| {
        a.on_delete = OnDelete::Keep { reason: "law" };
        b.on_delete = OnDelete::Keep { reason: "law" };
        b.limit = Limit::After(Period::Months(1));
        b.tables[0].counts_from = Some("id");
    });
    bench
        .expect(&sql, &kept_by_time, &[(at, KeyBlocksForEver)])
        .await;
    let never_goes = key(|a, b| {
        a.on_delete = OnDelete::Keep { reason: "law" };
        b.on_delete = OnDelete::Keep { reason: "law" };
        b.after.clear();
    });
    bench.expect(&sql, &never_goes, &[]).await;

    // Order through another class counts.
    let mut through = key(|_, b| b.after = vec!["c"]);
    let mut c = decided("c", owned("acme.c"));
    c.after = vec!["a"];
    through.parts[0].classes.push(c);
    let sql = format!("{sql} CREATE TABLE acme.c (id UUID, person_id UUID);");
    bench.expect(&sql, &through, &[]).await;
    // Its rows stay, so a hold on `a` stops there and would not keep what `a` points at.
    for class in &mut through.parts[0].classes {
        class.hold = CanHold::Yes;
        if class.name == "c" {
            only_blanked(class);
        }
    }
    bench
        .expect(&sql, &through, &[(at, KeyHoldNotShared)])
        .await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn kept_timed_rows_can_wait_for_each_other() {
    let bench = Bench::new().await;
    let make = |change: fn(&mut Class, &mut Class)| {
        key(|a, b| {
            for class in [&mut *a, &mut *b] {
                class.on_delete = OnDelete::Keep { reason: "law" };
                class.limit = Limit::After(Period::Days(30));
                class.tables[0].counts_from = Some("id");
            }
            a.tables[0].columns[2].same_person = false;
            change(a, b);
        })
    };
    let at = "acme.a.b_id";
    let blocks = [(at, KeyBlocksForEver), (at, KeyToOtherPerson)];
    let sql = key_sql("ON DELETE RESTRICT");
    bench.expect(&sql, &make(|_, _| {}), &[]).await;
    bench
        .expect(
            &key_sql("ON DELETE CASCADE"),
            &make(|_, _| {}),
            &[(at, KeyDeletesRows)],
        )
        .await;
    bench
        .expect(
            &key_sql("ON DELETE SET NULL"),
            &make(|_, _| {}),
            &[(at, KeyChangesRows)],
        )
        .await;
    bench
        .expect(
            &sql,
            &make(|a, _| a.limit = Limit::None { why: "law" }),
            &blocks,
        )
        .await;
    bench
        .expect(
            &sql,
            &make(|a, _| a.limit = Limit::After(Period::Days(31))),
            &blocks,
        )
        .await;
    bench
        .expect(&sql, &make(|a, _| a.tables[0].untimed = true), &blocks)
        .await;
    bench
        .expect(&sql, &make(|_, b| b.tables[0].untimed = true), &blocks)
        .await;
    bench
        .expect(&sql, &make(|_, b| b.on_delete = OnDelete::Delete), &blocks)
        .await;
    bench
        .expect(&sql, &make(|_, b| b.after.clear()), &[(at, KeyOutOfOrder)])
        .await;
    bench
        .expect(
            &sql,
            &make(|a, _| a.hold = CanHold::Yes),
            &[(at, KeyHoldNotShared)],
        )
        .await;
    bench.done().await;
}

/// A reply is in the same class as the post, and may be someone else's.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_key_inside_one_class_to_another_persons_row_is_refused() {
    let bench = Bench::new().await;
    let sql = |on_delete: &str| {
        format!(
            "CREATE TABLE acme.a (id UUID PRIMARY KEY, person_id UUID,
                 reply_to UUID REFERENCES acme.a (id) {on_delete});"
        )
    };
    let post = |mark: crate::Column| {
        register(vec![decided(
            "a",
            owned("acme.a").columns("reply_to", mark),
        )])
    };
    let at = "acme.a.reply_to";
    let (cascade, restrict) = (sql("ON DELETE CASCADE"), sql(""));
    let plain = || post(Kind::Plain.into());
    bench
        .expect(&cascade, &plain(), &[(at, KeyDeletesRows)])
        .await;
    bench
        .expect(&restrict, &plain(), &[(at, KeyToOtherPerson)])
        .await;
    let set_null = sql("ON DELETE SET NULL");
    bench
        .expect(&set_null, &plain(), &[(at, KeyChangesRows)])
        .await;
    let may_lose = post(Kind::MayLose.into());
    bench.expect(&set_null, &may_lose, &[]).await;
    for sql in [&cascade, &restrict] {
        bench
            .expect(sql, &post(Kind::Plain.same_person()), &[])
            .await;
    }

    // A child in its parent's class goes with it.
    let mut both = a();
    let child = Table::new(
        "acme.child",
        LeadsTo::Row {
            key: "a_id",
            table: "acme.a",
        },
    );
    both.tables.push(child.columns("a_id", Kind::Plain));
    let child = "CREATE TABLE acme.child (a_id UUID REFERENCES acme.a (id) ON DELETE CASCADE);";
    let sql = format!("{A}{child}");
    bench.expect(&sql, &register(vec![both]), &[]).await;
    bench.done().await;
}

/// `acme.note` hangs on `acme.a`, whose rows two classes share.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn each_class_that_shares_the_other_table_is_judged_by_itself() {
    let bench = Bench::new().await;
    let sql =
        format!("{A} CREATE TABLE acme.note (a_id UUID REFERENCES acme.a (id) ON DELETE CASCADE);");
    let shared = |key: crate::Column| {
        let mut one = decided("a", owned("acme.a").condition("person_id IS NULL"));
        let hangs = LeadsTo::Row {
            key: "a_id",
            table: "acme.a",
        };
        one.tables
            .push(Table::new("acme.note", hangs).columns("a_id", key));
        let two = decided("b", owned("acme.a").condition("person_id IS NOT NULL"));
        register(vec![one, two])
    };
    let other = [("acme.note.a_id", KeyDeletesRows)];
    bench
        .expect(&sql, &shared(Kind::Plain.into()), &other)
        .await;
    let same_person = shared(Kind::Plain.same_person());
    bench.expect(&sql, &same_person, &other).await;
    bench
        .expect(&sql, &shared(Kind::Plain.same_class()), &[])
        .await;

    // The mark means nothing if the class has no row there.
    let mut elsewhere = shared(Kind::Plain.same_class());
    elsewhere.parts[0].classes[0].tables.remove(0);
    elsewhere.parts[0].classes[1].tables[0].condition = None;
    bench.expect(&sql, &elsewhere, &other).await;
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn rows_that_go_by_time_alone_may_wait_for_each_other_and_nothing_more() {
    let bench = Bench::new().await;
    let sql = |on_delete: &str| {
        format!(
            "CREATE TABLE acme.run (id UUID PRIMARY KEY, ended_at TIMESTAMPTZ,
                 before UUID REFERENCES acme.run (id) {on_delete});"
        )
    };
    let run = |key: Kind, change: fn(&mut Class)| {
        let table = Table::new("acme.run", LeadsTo::Nobody)
            .columns("id ended_at", Kind::Plain)
            .columns("before", key)
            .counts_from("ended_at");
        let mut class = decided("run", table);
        class.on_delete = OnDelete::Keep { reason: "a log" };
        class.limit = Limit::After(Period::Days(9));
        change(&mut class);
        register(vec![class])
    };
    let at = "acme.run.before";
    let as_is = || run(Kind::Plain, |_| {});
    bench.expect(&sql(""), &as_is(), &[]).await;
    let cascade = sql("ON DELETE CASCADE");
    bench
        .expect(&cascade, &as_is(), &[(at, KeyDeletesRows)])
        .await;
    let set_null = sql("ON DELETE SET NULL");
    bench
        .expect(&set_null, &as_is(), &[(at, KeyChangesRows)])
        .await;
    bench
        .expect(&set_null, &run(Kind::MayLose, |_| {}), &[])
        .await;

    let held = run(Kind::Plain, |class| class.hold = CanHold::Yes);
    bench.expect(&sql(""), &held, &[]).await;
    let names_someone = run(Kind::Plain, |class| {
        class.tables[0].leads_to = LeadsTo::Person("id");
    });
    bench.expect(&sql(""), &names_someone, &[]).await;

    // Kept rows that name people also wait only for timed deletion.
    let both = format!(
        "{} CREATE TABLE acme.note (id UUID, person_id UUID, at DATE);",
        sql("")
    );
    let mixed = |note: Table| {
        let mut class = run(Kind::Plain, |_| {});
        let note = note.columns("at", Kind::Plain).counts_from("at");
        class.parts[0].classes[0].tables.push(note);
        class
    };
    let blames = mixed(owned("acme.note"));
    bench.expect(&both, &blames, &[]).await;
    let nobody = Table::new("acme.note", LeadsTo::Nobody).columns("id person_id", Kind::Plain);
    bench.expect(&both, &mixed(nobody), &[]).await;
    bench.done().await;
}

/// One class may blank some rows and delete others.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_blanked_class_may_delete_some_of_its_rows() {
    let bench = Bench::new().await;
    let live = || {
        Table::new("acme.a", LeadsTo::Person("person_id"))
            .columns("id", Kind::Plain)
            .columns("person_id", Kind::Person.blanked())
            .condition("id IS NULL")
    };
    let gone = || owned("acme.a").condition("id IS NOT NULL").rows_deleted();
    let mixed = |tables| {
        let mut class = decided("a", live());
        class.on_delete = OnDelete::Blank;
        class.tables = tables;
        class
    };
    bench
        .expect(A, &register(vec![mixed(vec![live(), gone()])]), &[])
        .await;
    // Nothing on a deleted row is blanked.
    let both = live().condition("id IS NOT NULL").rows_deleted();
    let marked = register(vec![mixed(vec![live(), both])]);
    bench
        .expect(A, &marked, &[("acme.a.person_id", Undecided)])
        .await;
    let mut kept = decided("a", owned("acme.a").rows_deleted());
    kept.on_delete = OnDelete::Keep { reason: "law" };
    bench
        .expect(A, &register(vec![kept]), &[("acme.a", Undecided)])
        .await;

    // A row that stays cannot hang on one that goes.
    let sql =
        format!("{A} CREATE TABLE acme.note (a_id UUID REFERENCES acme.a (id) ON DELETE CASCADE);");
    let note = |goes: bool| {
        let hangs = LeadsTo::Row {
            key: "a_id",
            table: "acme.a",
        };
        let mut note = Table::new("acme.note", hangs).columns("a_id", Kind::Plain);
        note.deletes_rows = goes;
        register(vec![mixed(vec![live(), gone(), note])])
    };
    bench
        .expect(&sql, &note(false), &[("acme.note.a_id", KeyDeletesRows)])
        .await;
    bench.expect(&sql, &note(true), &[]).await;
    bench.done().await;
}

/// A finding may be printed anywhere, so it must not hold what a row holds.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_finding_prints_names_and_never_a_row() {
    let db = database(&["CREATE SCHEMA acme;
        CREATE TABLE acme.a (email TEXT NOT NULL DEFAULT 'zephyrine@example.com');
        INSERT INTO acme.a DEFAULT VALUES;"])
    .await;
    let mut conn = db.pool().acquire().await.unwrap();
    let found = Register::default().check(&mut conn).await.unwrap();
    let text: Vec<_> = found.iter().map(ToString::to_string).collect();
    assert_eq!(text, ["acme.a: is in the database but not in the register"]);
    assert!(!format!("{found:?}").contains("zephyrine"));
    drop(conn);
    db.cleanup().await.unwrap();
}
