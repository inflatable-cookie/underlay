//! Tables of other shapes than Acme's usual ones, and builds that change between two runs.

use uuid::Uuid;

use super::bench::BY;
use super::deleting::ANN;
use super::exports::proved;
use super::going_back::{restore, Backup};
use super::office::{register, Office, HOST, WAIT};
use super::{decided, owned};
use crate::{
    CanHold, Class, Kind, LeadsTo, OnDelete, PrivacyAlert, Problem, RequestState, Table, Tables,
};

use RequestState::{Done, Held};

const BEA: Uuid = Uuid::from_u128(0xbea);

fn blanked(name: &'static str, table: Table) -> Class {
    Class {
        on_delete: OnDelete::Blank,
        hold: CanHold::Yes,
        ..decided(name, table)
    }
}

fn holdable(name: &'static str, table: Table) -> Class {
    Class {
        hold: CanHold::Yes,
        ..decided(name, table)
    }
}

/// Ann has a row in Acme's new table. Returns the office with that class.
async fn with(tables: &str, rows: &str, classes: Vec<Class>) -> Office {
    let mut office = Office::open().await;
    office.bench().run(tables).await;
    office
        .rebuild(|next| classes.into_iter().for_each(|class| next.add(class)))
        .await;
    office.join(ANN, "ann").await;
    let rows = rows.replace("ANN", &ANN.to_string());
    office.bench().run(rows).await;
    office
}

/// Its blank value differs each time, so nobody can see that it is blank.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_column_whose_default_is_always_new_is_cleared_once() {
    let table = Table::new("auth.users", LeadsTo::Person("id"))
        .columns("feed_token", Kind::Secret.blanked())
        .columns_only();
    let office = with(
        "ALTER TABLE auth.users ADD COLUMN feed_token UUID NOT NULL DEFAULT gen_random_uuid()",
        "UPDATE auth.users SET feed_token = 'ANN' WHERE id = 'ANN'",
        vec![blanked("acme.feed", table)],
    )
    .await;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Done);
    let token = format!("auth.users WHERE feed_token = '{ANN}'");
    assert_eq!(office.bench().count(&token).await, 0);
    let proof = "privacy.step WHERE class = 'acme.feed' AND counts = '{\"auth.users\": 1}'";
    assert_eq!(office.bench().count(proof).await, 1);
    office.done().await;
}

/// The law keeps a column on the account itself.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_empty_account_stays_while_a_kept_class_or_a_hold_needs_it() {
    let table = Table::new("auth.users", LeadsTo::Person("id"))
        .columns("tax_no", Kind::Personal)
        .columns_only();
    let tax = Class {
        on_delete: OnDelete::Keep { reason: "tax law" },
        ..decided("acme.tax", table)
    };
    let office = with(
        "ALTER TABLE auth.users ADD COLUMN tax_no TEXT",
        "UPDATE auth.users SET tax_no = 'T1' WHERE id = 'ANN'",
        vec![tax],
    )
    .await;
    let request = office.waited(ANN).await;
    office.finish(request).await;
    office
        .bench()
        .run("DELETE FROM acme.left_us; UPDATE delivery.erasure SET person_id = NULL")
        .await;
    let shell = format!("auth.users WHERE id = '{ANN}'");
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(office.bench().count(&shell).await, 1);
    // Everyone's accounts are held, so nothing names her.
    let hold = office.bench().hold("auth.account", None).await;
    let hold = hold.unwrap().id;
    let emptied = "UPDATE auth.users SET tax_no = NULL";
    office.bench().run(emptied).await;
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(office.bench().count(&shell).await, 1);
    office
        .privacy()
        .end_hold(hold, BY, "settled")
        .await
        .unwrap();
    office.privacy().run_schedule().await.unwrap();
    assert_eq!(office.bench().count(&shell).await, 0);
    office.done().await;
}

/// Ann marked a review of no essay, so the first way to a person leads nowhere.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_second_person_is_found_on_a_row_whose_key_is_null() {
    let essays = Table::new("acme.essay", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person.blanked());
    let essay = LeadsTo::Row {
        key: "essay_id",
        table: "acme.essay",
    };
    let reviews = Table::new("acme.review", essay)
        .also("marker_id", "is_done")
        .columns("id is_done", Kind::Plain)
        .columns("essay_id", Kind::Plain.stays())
        .columns("marker_id", Kind::Person.blanked())
        .columns("words", Kind::OwnText.blanked().about_second());
    let office = with(
        "CREATE TABLE acme.essay (id UUID PRIMARY KEY, person_id UUID);
         CREATE TABLE acme.review (id UUID PRIMARY KEY, essay_id UUID REFERENCES acme.essay (id),
             marker_id UUID, is_done BOOLEAN, words TEXT)",
        "INSERT INTO acme.essay VALUES ('ANN', 'ANN');
         INSERT INTO acme.review VALUES (gen_random_uuid(), NULL, 'ANN', TRUE, 'ann-review'),
             (gen_random_uuid(), 'ANN', NULL, NULL, 'ann-none')",
        vec![
            blanked("acme.essays", essays),
            blanked("acme.reviews", reviews),
        ],
    )
    .await;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-review").await, []);
    office.done().await;
}

fn trips() -> (Class, Class) {
    let trips = Table::new("acme.trip", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person.blanked());
    let trip = LeadsTo::Row {
        key: "trip_id",
        table: "acme.trip",
    };
    let stops = Table::new("acme.stopover", trip)
        .columns("id trip_id", Kind::Plain)
        .columns("words", Kind::OwnText);
    (
        blanked("acme.trips", trips),
        holdable("acme.stopovers", stops),
    )
}

const TRIPS: &str = "CREATE TABLE acme.trip (id UUID PRIMARY KEY, person_id UUID);
    CREATE TABLE acme.stopover (id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        trip_id UUID NOT NULL REFERENCES acme.trip (id), words TEXT)";
const TRIP: &str = "INSERT INTO acme.trip VALUES ('ANN', 'ANN');
    INSERT INTO acme.stopover (trip_id, words) VALUES ('ANN', 'ann-stopover')";

/// The trip stays without its person, so nobody could find the stopovers after it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn rows_that_lead_through_a_blanked_one_go_first_and_hold_it() {
    let (trips, stops) = trips();
    // Nobody wrote the order down.
    let office = with(TRIPS, TRIP, vec![trips, stops]).await;
    let hold = office.bench().hold("acme.stopovers", Some(ANN)).await;
    let hold = hold.unwrap().id;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Held);
    let steps = office.steps(request).await;
    let held: Vec<_> = steps.iter().map(|(class, ..)| class.as_str()).collect();
    assert_eq!(held, ["acme.stopovers", "acme.trips"]);
    let named = "acme.trip WHERE person_id IS NOT NULL";
    assert_eq!(office.bench().count(named).await, 1);
    office
        .privacy()
        .end_hold(hold, BY, "settled")
        .await
        .unwrap();
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-stopover").await, []);
    assert_eq!(office.bench().count(named).await, 0);
    office.done().await;
}

/// A late stopover comes after they were cleared, and before the trip loses its person.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_is_not_blanked_while_late_rows_lead_through_it() {
    let (trips, stops) = trips();
    let office = with(TRIPS, TRIP, vec![trips, stops]).await;
    let request = office.waited(ANN).await;
    let hold = office.bench().hold("acme.trips", Some(ANN)).await;
    let hold = hold.unwrap().id;
    office.run(request).await;
    assert_eq!(office.bench().count("acme.stopover").await, 0);
    let late = format!("INSERT INTO acme.stopover (trip_id, words) VALUES ('{ANN}', 'ann-late')");
    office.bench().run(late).await;
    office
        .privacy()
        .end_hold(hold, BY, "settled")
        .await
        .unwrap();
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-late").await, []);
    office.done().await;
}

/// Payments go first, except before what leads to a person only through one.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn rows_that_lead_through_a_payment_go_before_it() {
    let payment = LeadsTo::Row {
        key: "payment_id",
        table: "payment.payment",
    };
    let tickets = Table::new("acme.ticket", payment)
        .columns("id payment_id", Kind::Plain)
        .columns("seat_name", Kind::OwnText);
    let office = with(
        "CREATE TABLE acme.ticket (id UUID PRIMARY KEY,
             payment_id UUID NOT NULL REFERENCES payment.payment (id), seat_name TEXT)",
        "INSERT INTO acme.ticket SELECT gen_random_uuid(), id, 'ann-seat'
             FROM payment.payment WHERE person_id = 'ANN'",
        vec![decided("acme.tickets", tickets)],
    )
    .await;
    assert_eq!(office.bench().count("acme.ticket").await, 1);
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-seat").await, []);
    office.done().await;
}

/// It was kept when it started, and today's rules delete it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_class_that_is_no_longer_kept_is_cleared_too() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    office
        .rebuild(|next| {
            next.change("acme.customers", |class| {
                class.on_delete = OnDelete::Keep { reason: "a law" };
            });
        })
        .await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    office.restart_at(0).await;
    office.bench().alerts();
    assert_eq!(office.turns(request).await, Done);
    office.assert_gone(ANN, "ann").await;
    // What only the start could have found may be left, so staff have to look.
    let alert = PrivacyAlert::ClassNotCleared {
        request,
        class: "acme.customers".into(),
        code: "was_kept",
    };
    assert_eq!(office.bench().alerts(), [alert]);
    office.done().await;
}

/// One build keeps what the build before had already deleted, and the next does not.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_class_that_was_kept_for_a_while_keeps_its_proof() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    office
        .rebuild(|next| {
            next.change("acme.customers", |class| {
                class.on_delete = OnDelete::Keep { reason: "a law" };
            });
        })
        .await;
    office.run(request).await;
    office.restart_at(0).await;
    assert_eq!(office.turns(request).await, Done);
    let proof = "privacy.step WHERE class = 'acme.customers' AND action = 'deleted'
        AND counts = '{\"acme.customer\": 1}'";
    assert_eq!(office.bench().count(proof).await, 1);
    office.done().await;
}

/// The note is about whoever ticked the row. Whichever class takes away who that was, the
/// note goes first, a hold on it keeps them, and the deletion of the row's first person
/// leaves both.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_column_is_cleared_before_what_says_whose_it_is() {
    let ticks = Table::new("acme.tick", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person.blanked());
    let by_ticker = Table::new("acme.tick", LeadsTo::Person("ticker_id")).columns_only();
    let of_both = Table::new("acme.tick", LeadsTo::Person("person_id"))
        .also("ticker_id", "TRUE")
        .columns("note", Kind::OwnText.blanked().about_second())
        .columns_only();
    let taken = |table: &Table| table.clone().columns("ticker_id", Kind::Person.blanked());
    let note = by_ticker.clone().columns("note", Kind::OwnText.blanked());
    let note = blanked("shop.notes", note);
    let second = taken(&ticks).also("ticker_id", "TRUE");
    let shapes = [
        (second.clone(), vec![note.clone()]),
        (second, vec![blanked("shop.notes", of_both)]),
        // Another class of columns has the person.
        (
            ticks,
            vec![blanked("shop.tickers", taken(&by_ticker)), note],
        ),
    ];
    for (number, (ticks, shop)) in shapes.into_iter().enumerate() {
        let mut office = Office::open().await;
        office
            .bench()
            .run(
                "CREATE TABLE acme.tick (id UUID PRIMARY KEY, person_id UUID, ticker_id UUID,
                     note TEXT)",
            )
            .await;
        let mut next = register();
        next.add(blanked("acme.ticks", ticks));
        next.parts.push(Tables {
            part: "shop",
            classes: shop,
            ..Tables::default()
        });
        office.restart_with(next, 0).await;
        assert_eq!(office.privacy().paused_by(), [], "shape {number}");
        office.join(ANN, "ann").await;
        office.join(BEA, "bea").await;
        let tick = format!("INSERT INTO acme.tick VALUES ('{ANN}', '{BEA}', '{ANN}', 'ann-note')");
        office.bench().run(tick).await;
        let request = office.waited(BEA).await;
        assert_eq!(office.turns(request).await, Done, "shape {number}");
        let hold = office.bench().hold("shop.notes", Some(ANN)).await;
        let request = office.waited(ANN).await;
        assert_eq!(office.turns(request).await, Held, "shape {number}");
        let leads = format!("acme.tick WHERE ticker_id = '{ANN}' AND note = 'ann-note'");
        assert_eq!(office.bench().count(&leads).await, 1, "shape {number}");
        let hold = hold.unwrap().id;
        let ended = office.privacy().end_hold(hold, BY, "settled").await;
        ended.unwrap();
        assert_eq!(office.turns(request).await, Done, "shape {number}");
        assert_eq!(office.find("ann-note").await, [], "shape {number}");
        office.done().await;
    }
}

/// Ann's essay goes, so its review forgets which essay it was, but not when Bea goes first.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_key_to_the_first_person_stays_when_the_second_goes() {
    let essays = Class {
        after: vec!["acme.reviews"],
        ..holdable("acme.essays", owned("acme.essay"))
    };
    let essay = LeadsTo::Row {
        key: "essay_id",
        table: "acme.essay",
    };
    let reviews = Table::new("acme.review", essay)
        .also("marker_id", "TRUE")
        .columns("id", Kind::Plain)
        .columns("essay_id", Kind::Plain.blanked().same_person())
        .columns("marker_id", Kind::Person.blanked())
        .columns("about", Kind::OwnText.blanked().about_first());
    let office = with(
        "CREATE TABLE acme.essay (id UUID PRIMARY KEY, person_id UUID);
         CREATE TABLE acme.review (id UUID PRIMARY KEY, essay_id UUID REFERENCES acme.essay (id),
             marker_id UUID, about TEXT)",
        &format!(
            "INSERT INTO acme.essay VALUES ('ANN', 'ANN');
             INSERT INTO acme.review VALUES ('ANN', 'ANN', '{BEA}', 'ann-about')"
        ),
        vec![essays, blanked("acme.reviews", reviews)],
    )
    .await;
    assert_eq!(office.privacy().paused_by(), []);
    office.join(BEA, "bea").await;
    for person in [BEA, ANN] {
        assert_eq!(office.bench().count("acme.essay").await, 1);
        let request = office.waited(person).await;
        assert_eq!(office.turns(request).await, Done);
    }
    assert_eq!(office.find("ann-about").await, []);
    office.done().await;
}

/// The class that waits cannot go before one that nobody knew at the start.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_new_class_that_must_go_first_does_not_block_the_old_one() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let hold = office.bench().hold("acme.customers", Some(ANN)).await;
    let hold = hold.unwrap().id;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Held);
    office
        .bench()
        .run(format!(
            "CREATE TABLE acme.order (id UUID PRIMARY KEY, person_id UUID,
                 customer_id UUID REFERENCES acme.customer (id));
             INSERT INTO acme.order SELECT gen_random_uuid(), person_id, id
                 FROM acme.customer WHERE person_id = '{ANN}'"
        ))
        .await;
    let orders = owned("acme.order").columns("customer_id", Kind::Plain.same_person());
    office
        .rebuild(|next| {
            next.add(holdable("acme.orders", orders));
            next.change("acme.customers", |class| class.after = vec!["acme.orders"]);
        })
        .await;
    office
        .privacy()
        .end_hold(hold, BY, "settled")
        .await
        .unwrap();
    assert_eq!(office.turns(request).await, Done);
    office.assert_gone(ANN, "ann").await;
    office.done().await;
}

/// Its proof is under the old name, and there was nothing left to do under the new one.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_new_name_after_it_was_cleared_loses_no_proof() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    let mut next = register();
    next.change("acme.customers", |class| class.name = "acme.clients");
    let next = next.renamed("acme.clients", "acme.customers");
    office.restart_with(next, 0).await;
    assert_eq!(office.turns(request).await, Done);
    let proof: Vec<(String, String)> = sqlx::query_as(
        "SELECT class, action FROM privacy.step
         WHERE class IN ('acme.clients', 'acme.customers') ORDER BY class",
    )
    .fetch_all(office.bench().pool())
    .await
    .unwrap();
    let proof: Vec<_> = { proof.iter() }
        .map(|(class, action)| (class.as_str(), action.as_str()))
        .collect();
    assert_eq!(
        proof,
        [("acme.clients", "nothing"), ("acme.customers", "deleted")]
    );
    office.done().await;
}

/// One ID that the system elsewhere never accepts, among good ones.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_id_that_a_provider_refuses_keeps_out_no_other() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    office
        .bench()
        .run(format!(
            "INSERT INTO acme.customer (person_id, crm_id) VALUES ('{ANN}', 'a-bad-one')"
        ))
        .await;
    office
        .acme
        .bad_ids
        .lock()
        .unwrap()
        .insert("a-bad-one".into());
    let request = office.waited(ANN).await;
    for _ in 0..5 {
        office.run(request).await;
    }
    assert!(office.acme.crm.lock().unwrap().is_empty());
    let alert = PrivacyAlert::ClassNotCleared {
        request,
        class: "acme.crm".into(),
        code: "bad_id",
    };
    assert!(office.bench().alerts().contains(&alert));
    office.acme.bad_ids.lock().unwrap().clear();
    office.finish(request).await;
    let proof = "privacy.step WHERE counts = '{\"copies\": 2}'";
    assert_eq!(office.bench().count(proof).await, 1);
    office.done().await;
}

/// An app may call its own class whatever it likes.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_apps_own_class_with_a_name_like_sign_in_is_cleared() {
    let table = Table::new("auth.users", LeadsTo::Person("id"))
        .columns("nick", Kind::Personal.blanked())
        .columns_only();
    let office = with(
        "ALTER TABLE auth.users ADD COLUMN nick TEXT",
        "UPDATE auth.users SET nick = 'ann-nick' WHERE id = 'ANN'",
        vec![blanked("auth.nick", table)],
    )
    .await;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-nick").await, []);
    office.done().await;
}

/// No class that waits needs the address, until a new build brings one that does.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_class_that_comes_late_still_finds_rows_by_address() {
    let mut office = Office::open().await;
    office.join(ANN, "ann").await;
    let hold = office.bench().hold("acme.customers", Some(ANN)).await;
    let hold = hold.unwrap().id;
    let desk = proved("desk@example.com", Some(("2025-01-01", "2025-06-01")));
    let request = office.ask(Some(ANN), vec![desk]).await;
    office.approve(request).await.unwrap();
    office.pass(request, WAIT).await;
    assert_eq!(office.turns(request).await, Held);
    office
        .bench()
        .run(
            "CREATE TABLE acme.post (id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
                 person_id UUID, address TEXT, written_at TIMESTAMPTZ, words TEXT);
             INSERT INTO acme.post (address, written_at, words) VALUES
                 ('desk@example.com', '2025-02-15Z', 'dee-post'),
                 ('desk@example.com', '2025-09-15Z', 'later-post')",
        )
        .await;
    let post = LeadsTo::PersonOrAddress {
        person: "person_id",
        address: "address",
        written_at: "written_at",
    };
    let posts = Table::new("acme.post", post)
        .columns("id written_at", Kind::Plain)
        .columns("person_id", Kind::Person)
        .columns("address", Kind::Personal)
        .columns("words", Kind::OwnText);
    office
        .rebuild(|next| next.add(decided("acme.posts", posts)))
        .await;
    office
        .privacy()
        .end_hold(hold, BY, "settled")
        .await
        .unwrap();
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("dee-post").await, []);
    assert_eq!(office.bench().count("acme.post").await, 1);
    let named = "privacy.request WHERE known_as IS NOT NULL OR person_id IS NOT NULL";
    assert_eq!(office.bench().count(named).await, 0);
    office.done().await;
}

/// Each class has some of the trips, and the stopovers do not say whose.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn rows_that_lead_through_a_table_of_two_classes_go_before_both() {
    let trips = |name, when| {
        let table = Table::new("acme.trip", LeadsTo::Person("person_id"))
            .condition(when)
            .columns("id kind", Kind::Plain)
            .columns("person_id", Kind::Person.blanked());
        blanked(name, table)
    };
    let tables = TRIPS.replace("person_id UUID)", "person_id UUID, kind TEXT NOT NULL)");
    let rows = TRIP.replace("('ANN', 'ANN')", "('ANN', 'ANN', 'b')");
    let classes = vec![
        trips("acme.trips_a", "kind = 'a'"),
        trips("acme.trips_b", "kind = 'b'"),
        self::trips().1,
    ];
    let office = with(&tables, &rows, classes).await;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-stopover").await, []);
    office.done().await;
}

/// The payment stays without its person, and the note is the product's.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_products_column_on_a_payment_is_cleared_before_the_payment() {
    let table = Table::new("payment.payment", LeadsTo::Person("person_id"))
        .columns("gift_note", Kind::OwnText.blanked())
        .columns_only();
    let office = with(
        "ALTER TABLE payment.payment ADD COLUMN gift_note TEXT",
        "UPDATE payment.payment SET gift_note = 'ann-gift' WHERE person_id = 'ANN'",
        vec![blanked("acme.gifts", table)],
    )
    .await;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-gift").await, []);
    office.done().await;
}

/// Bob marked Ann's essay, and his reviews are held. Once they are not, what they say
/// about her must still be found. Her essay stays, so the draft it points at does too.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_hold_on_someone_else_keeps_only_what_leads_to_the_held_row() {
    let essays = Table::new("acme.essay", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person.blanked())
        .columns("draft_id", Kind::Plain.blanked().same_person());
    let draft = owned("acme.draft").columns("words", Kind::OwnText);
    let drafts = Class {
        after: vec!["acme.essays"],
        ..holdable("acme.drafts", draft)
    };
    let essay = LeadsTo::Row {
        key: "essay_id",
        table: "acme.essay",
    };
    let reviews = Table::new("acme.review", essay)
        .also("marker_id", "TRUE")
        .columns("id", Kind::Plain)
        .columns("essay_id", Kind::Plain.stays())
        .columns("marker_id", Kind::Person.blanked())
        .columns("about", Kind::OwnText.blanked().about_first())
        .columns("words", Kind::OwnText.blanked().about_second());
    let classes = [
        drafts,
        blanked("acme.essays", essays),
        blanked("acme.reviews", reviews),
    ];
    let review = format!(
        "INSERT INTO acme.draft VALUES ('ANN', 'ANN', 'ann-draft');
         INSERT INTO acme.essay VALUES ('ANN', 'ANN', 'ANN');
         INSERT INTO acme.review VALUES (gen_random_uuid(), 'ANN', '{HOST}', 'ann-about', 'bobs')"
    );
    let mut office = with(
        "CREATE TABLE acme.draft (id UUID PRIMARY KEY, person_id UUID, words TEXT);
         CREATE TABLE acme.essay (id UUID PRIMARY KEY, person_id UUID,
             draft_id UUID REFERENCES acme.draft (id));
         CREATE TABLE acme.review (id UUID PRIMARY KEY, essay_id UUID REFERENCES acme.essay (id),
             marker_id UUID, about TEXT, words TEXT)",
        &review,
        classes.to_vec(),
    )
    .await;
    let hold = office.bench().hold("acme.reviews", Some(HOST)).await;
    let hold = hold.unwrap().id;
    let backup = Backup::take(&office).await;
    let request = office.waited(ANN).await;
    for number in 0..2 {
        if number == 1 {
            backup.put_back().await;
            let mut next = register();
            classes.iter().for_each(|class| next.add(class.clone()));
            office.restart_with(next, number).await;
            restore(&office).await;
        }
        assert_eq!(office.turns(request).await, Held);
        let steps = office.steps(request).await;
        let held: Vec<_> = { steps.iter() }
            .map(|(class, state, _)| (class.as_str(), state.as_str()))
            .collect();
        let stay = ["acme.drafts", "acme.essays", "acme.reviews"];
        assert_eq!(held, stay.map(|class| (class, "held")));
        // The address is free again.
        let used = "auth.users WHERE email = 'ann@example.com'";
        assert_eq!(office.bench().count(used).await, 0);
    }
    office
        .privacy()
        .end_hold(hold, BY, "settled")
        .await
        .unwrap();
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-about").await, []);
    assert_eq!(office.find("ann-draft").await, []);
    let bobs = format!("acme.review WHERE marker_id = '{HOST}' AND words = 'bobs'");
    assert_eq!(office.bench().count(&bobs).await, 1);
    backup.drop().await;
    office.done().await;
}

/// Both at once: it was kept when it started, and its blank value is always new.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_kept_column_that_is_cleared_from_now_on_is_cleared_once() {
    let feed = |kind: crate::Column, on_delete| {
        let table = Table::new("auth.users", LeadsTo::Person("id"))
            .columns("feed_token", kind)
            .columns_only();
        Class {
            on_delete,
            ..blanked("acme.feed", table)
        }
    };
    let keep = OnDelete::Keep { reason: "a law" };
    let mut office = with(
        "ALTER TABLE auth.users ADD COLUMN feed_token UUID NOT NULL DEFAULT gen_random_uuid()",
        "UPDATE auth.users SET feed_token = 'ANN' WHERE id = 'ANN'",
        vec![feed(Kind::Secret.into(), keep)],
    )
    .await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    office
        .rebuild(|next| next.add(feed(Kind::Secret.blanked(), OnDelete::Blank)))
        .await;
    assert_eq!(office.turns(request).await, Done);
    let token = format!("auth.users WHERE feed_token = '{ANN}'");
    assert_eq!(office.bench().count(&token).await, 0);
    office.done().await;
}

/// A sign-in method moves when it is removed, so what hangs on it would be nobody's.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_row_that_leads_through_a_sign_in_method_is_refused() {
    let method = LeadsTo::Row {
        key: "credential_id",
        table: "auth.credential",
    };
    let labels = Table::new("acme.label", method)
        .columns("credential_id", Kind::Plain)
        .columns("words", Kind::OwnText);
    let mut office = Office::open().await;
    let table = "CREATE TABLE acme.label (credential_id UUID, words TEXT)";
    office.bench().run(table).await;
    let mut next = register();
    next.add(decided("acme.labels", labels));
    office.restart_with(next, 0).await;
    let mut conn = office.bench().pool().acquire().await.unwrap();
    let found = super::findings(&mut conn, office.privacy().register()).await;
    assert_eq!(found, [("acme.label".into(), Problem::LeadsToNobody)]);
    drop(conn);
    office.done().await;
}

/// The check refuses it, and an app that runs it all the same must not crash.
#[test]
fn two_classes_that_lead_through_each_other_end_every_search() {
    let own = |table| {
        Table::new(table, LeadsTo::Person("person_id"))
            .columns("person_id", Kind::Person.blanked())
            .columns("id", Kind::Plain)
    };
    let hangs = |table, on| {
        let row = LeadsTo::Row {
            key: "row_id",
            table: on,
        };
        Table::new(table, row).columns("row_id", Kind::Plain)
    };
    let mut one = blanked("acme.one", own("acme.a"));
    one.tables.push(hangs("acme.b", "acme.c"));
    let mut two = blanked("acme.two", own("acme.c"));
    two.tables.push(hangs("acme.d", "acme.a"));
    let other = blanked("acme.other", own("acme.e"));
    let register = super::register(vec![one, two, other]);
    assert!(register.is_before("acme.one", "acme.one"));
    let one = register.class("acme.one").unwrap();
    assert!(register.covers("acme.two", &[], one));
    assert!(!register.covers("acme.other", &[], one));
}

/// A late value is seen by its difference from the default, also from one with a bracket.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_late_value_in_a_column_that_cannot_be_null_is_cleared() {
    let table = Table::new("acme.pref", LeadsTo::Person("person_id"))
        .columns("id", Kind::Plain)
        .columns("person_id", Kind::Person.stays())
        .columns("nickname short", Kind::Personal.blanked());
    let insert = |word: &str| {
        format!(
            "INSERT INTO acme.pref (person_id, nickname, short) VALUES ('ANN', '{word}', '{word}')"
        )
    };
    let office = with(
        "CREATE TABLE acme.pref (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), person_id UUID,
             nickname TEXT NOT NULL DEFAULT '(none)',
             short VARCHAR(20) NOT NULL DEFAULT ''::varchar(20))",
        &insert("ann-first"),
        vec![blanked("acme.prefs", table)],
    )
    .await;
    let request = office.waited(ANN).await;
    office.run(request).await;
    let late = insert("ann-second").replace("ANN", &ANN.to_string());
    office.bench().run(late).await;
    assert_eq!(office.turns(request).await, Done);
    assert_eq!(office.find("ann-(first|second)").await, []);
    office.done().await;
}

/// All that they had was a subscription that ended.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_proof_counts_a_subscription() {
    let office = Office::open().await;
    office.join(ANN, "ann").await;
    let only = format!(
        "DELETE FROM payment.refund; DELETE FROM payment.payment;
         INSERT INTO payment.subscription (id, account_id, source, status, person_id, ended_at)
         VALUES (gen_random_uuid(), '{BY}', 'found', 'canceled', '{ANN}', now())"
    );
    office.bench().run(only).await;
    let request = office.waited(ANN).await;
    assert_eq!(office.turns(request).await, Done);
    let proof = "privacy.step WHERE class = 'payment.link' AND action = 'blanked'
        AND counts = '{\"payment.subscription\": 1}'";
    assert_eq!(office.bench().count(proof).await, 1);
    office.done().await;
}
