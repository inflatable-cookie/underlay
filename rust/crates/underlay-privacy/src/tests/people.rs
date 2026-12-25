//! Deleting people because their time is up, and what may not be started at all.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use super::bench::BY;
use super::deleting::{ANN, CAT};
use super::office::{Office, WAIT};
use crate::settings::StartError;
use crate::{
    Approval, DeletionSettings, Part, PeopleRule, Period, PrivacyAlert, RequestState, WaitingRun,
};

const LEFT: PeopleRule = PeopleRule {
    name: "acme.leavers",
    due: "SELECT person_id, left_at FROM acme.member",
    after: Period::Days(30),
};

/// Nobody approves anything, and the rules run.
async fn office(people: Vec<PeopleRule>) -> Office {
    Office::with(Approval::Nobody, people).await
}

/// The schedule runs. Gives the run of this rule that waits for someone.
async fn day(office: &Office) -> Option<WaitingRun> {
    office.privacy().run_schedule().await.unwrap();
    let waiting = office.privacy().runs_to_confirm().await.unwrap();
    waiting.into_iter().find(|run| run.class == LEFT.name)
}

async fn confirm(office: &Office) {
    let run = day(office).await.unwrap();
    office.privacy().confirm_run(run.id, BY).await.unwrap();
    assert!(day(office).await.is_none());
}

/// Members who left so long ago, numbered from here.
async fn members(office: &Office, from: u32, many: u32, left: &str) {
    let to = from + many - 1;
    let id = "('00000000-0000-0000-0001-' || lpad(n::text, 12, '0'))::uuid";
    office
        .bench()
        .run(format!(
            "INSERT INTO auth.users (id, email, status)
                 SELECT {id}, 'm' || n || '@example.com', 'active'
                 FROM generate_series({from}, {to}) AS n;
             INSERT INTO acme.member SELECT {id}, {left} FROM generate_series({from}, {to}) AS n"
        ))
        .await;
}

/// Ann or Cat left, and did not sign in since.
async fn leave(office: &Office, person: Uuid) {
    let ago = "now() - interval '40 days'";
    office
        .bench()
        .run(format!(
            "UPDATE acme.member SET left_at = {ago} WHERE person_id = '{person}';
             UPDATE auth.session SET created_at = {ago}, last_used_at = {ago}
                 WHERE user_id = '{person}'"
        ))
        .await;
}

async fn asked(office: &Office) -> i64 {
    let ours = "privacy.request WHERE asked_by = 'schedule' AND rule = 'acme.leavers'";
    office.bench().count(ours).await
}

async fn request_of(office: &Office, person: Uuid) -> Uuid {
    let newest = "SELECT id FROM privacy.request WHERE person_id = $1
        ORDER BY created_at DESC LIMIT 1";
    let request = sqlx::query_scalar(newest).bind(person);
    request.fetch_one(office.bench().pool()).await.unwrap()
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_rule_about_people_stops_like_any_other() {
    let office = office(vec![LEFT]).await;
    members(&office, 1, 25, "now() - interval '40 days'").await;
    members(&office, 26, 5, "NULL").await;
    members(&office, 31, 5, "now() - interval '29 days'").await;
    // One signed in since, one is deleted already, and one was asked for by staff.
    office
        .bench()
        .run(
            "INSERT INTO auth.session (id, user_id, roles, is_active, status, revoked_at,
                 access_token_fingerprint, refresh_token_fingerprint, refresh_token_id,
                 refresh_token_version, access_token_expires_at, refresh_token_expires_at,
                 last_used_at, created_at)
             SELECT gen_random_uuid(), id, '[]', FALSE, 'revoked', now(), 'a', 'b',
                 gen_random_uuid(), 1, now(), now(), now() - interval '5 days',
                 now() - interval '50 days'
             FROM auth.users WHERE email = 'm1@example.com';
             UPDATE auth.users SET status = 'deleted' WHERE email = 'm2@example.com';",
        )
        .await;
    let third = "00000000-0000-0000-0001-000000000003".parse().unwrap();
    office.ask(Some(third), Vec::new()).await;

    // First it only counts, however often. The other account is staff.
    for _ in 0..2 {
        let run = day(&office).await.unwrap();
        assert_eq!((run.dry_run, run.found, run.total), (true, 22, 35));
        assert!(run.rule.contains("30") && run.rule.contains(LEFT.due));
        assert_eq!(asked(&office).await, 0);
    }
    // One more left since. Only as many go as someone saw.
    let run = day(&office).await.unwrap();
    office.privacy().confirm_run(run.id, BY).await.unwrap();
    members(&office, 36, 1, "now() - interval '90 days'").await;
    assert!(day(&office).await.is_none());
    assert_eq!(asked(&office).await, 22);
    let doubled = "(SELECT person_id FROM privacy.request GROUP BY 1 HAVING count(*) > 1) AS d";
    assert_eq!(office.bench().count(doubled).await, 0);
    // The rule is trusted now, for a few.
    assert!(day(&office).await.is_none());
    assert_eq!(asked(&office).await, 23);
    // A mistake makes many people due at once.
    members(&office, 100, 21, "now() - interval '40 days'").await;
    let run = day(&office).await.unwrap();
    assert_eq!((run.dry_run, run.found), (false, 21));
    assert_eq!(asked(&office).await, 23);
    // Over 20 is fine where it is a tenth at most.
    members(&office, 200, 200, "NULL").await;
    assert!(day(&office).await.is_none() || asked(&office).await == 44);
    assert_eq!(asked(&office).await, 44);
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_who_left_long_ago_goes_with_nobody_approving() {
    let office = office(vec![LEFT]).await;
    office.join(ANN, "ann").await;
    office.join(CAT, "cat").await;
    leave(&office, ANN).await;
    confirm(&office).await;
    assert_eq!(asked(&office).await, 1);
    let request = request_of(&office, ANN).await;
    assert_eq!(office.run(request).await, RequestState::Approved);
    assert_eq!(office.acme.warned.lock().unwrap().len(), 1);
    office.pass(request, "2 days").await;
    assert_eq!(office.run(request).await, RequestState::Approved);
    office.pass(request, WAIT).await;
    office.finish(request).await;
    office.assert_gone(ANN, "ann").await;
    assert_eq!(asked(&office).await, 1);
    // Their empty account goes too, once contract 061 has nothing about them.
    office
        .bench()
        .run("UPDATE delivery.erasure SET person_id = NULL; DELETE FROM acme.left_us")
        .await;
    let shell = format!("auth.users WHERE id = '{ANN}'");
    assert!(day(&office).await.is_none());
    assert_eq!(office.bench().count(&shell).await, 0);
    let cat = format!("auth.users WHERE id = '{CAT}' AND status = 'active'");
    assert_eq!(office.bench().count(&cat).await, 1);
    office.done().await;
}

/// Each of these comes after they were asked for, warned and waited out.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_who_came_back_stays_and_their_time_starts_again() {
    let office = office(vec![LEFT]).await;
    office.join(ANN, "ann").await;
    leave(&office, ANN).await;
    confirm(&office).await;
    let session = format!("UPDATE auth.session SET last_used_at = now() WHERE user_id = '{ANN}'");
    let joined = format!("UPDATE acme.member SET left_at = NULL WHERE person_id = '{ANN}'");
    for back in [session, joined, String::new()] {
        leave(&office, ANN).await;
        // Not again the day after, whatever happened to the last one.
        let over = "UPDATE privacy.request SET closed_at = now() - interval '31 days'
             WHERE closed_at IS NOT NULL";
        let before = asked(&office).await;
        assert!(day(&office).await.is_none());
        assert!(asked(&office).await - before <= i64::from(before == 0));
        office.bench().run(over).await;
        assert!(day(&office).await.is_none());
        let request = request_of(&office, ANN).await;
        assert_eq!(office.run(request).await, RequestState::Approved);
        office.pass(request, WAIT).await;
        if back.is_empty() {
            office.privacy().withdraw(request, ANN).await.unwrap();
        } else {
            office.bench().run(&back).await;
        }
        assert_eq!(office.run(request).await, RequestState::Withdrawn);
        let reason = if back.is_empty() {
            "by_person"
        } else {
            "no_longer_due"
        };
        let row = format!("privacy.request WHERE id = '{request}' AND close_reason = '{reason}'");
        assert_eq!(office.bench().count(&row).await, 1, "{back}");
    }
    assert_eq!(
        office
            .bench()
            .count("acme.note WHERE words = 'ann-words'")
            .await,
        1
    );
    assert!(office.acme.crm.lock().unwrap().contains("ann-crm"));
    office.done().await;
}

/// Their app renews the session, which locks nothing else, while the start asks if they are due.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_who_comes_back_during_the_start_stays() {
    let office = office(vec![LEFT]).await;
    office.join(ANN, "ann").await;
    leave(&office, ANN).await;
    confirm(&office).await;
    let request = request_of(&office, ANN).await;
    assert_eq!(office.run(request).await, RequestState::Approved);
    office.pass(request, WAIT).await;
    let mut renewal = office.bench().pool().begin().await.unwrap();
    sqlx::query("UPDATE auth.session SET last_used_at = clock_timestamp() WHERE user_id = $1")
        .bind(ANN)
        .execute(&mut *renewal)
        .await
        .unwrap();
    let commits = async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        renewal.commit().await.unwrap();
    };
    let (state, ()) = tokio::join!(office.run(request), commits);
    assert_eq!(state, RequestState::Withdrawn);
    let open = format!("auth.users WHERE id = '{ANN}' AND status = 'active'");
    assert_eq!(office.bench().count(&open).await, 1);
    office.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_rule_that_does_not_run_or_is_gone_keeps_nobody_elses_out() {
    let wrong = PeopleRule {
        name: "acme.wrong",
        due: "SELECT person_id, gone_at AS left_at FROM acme.member",
        after: Period::Days(30),
    };
    let same = PeopleRule {
        name: "acme.same",
        ..LEFT
    };
    let mut office = office(vec![wrong, LEFT, same]).await;
    office.join(ANN, "ann").await;
    leave(&office, ANN).await;
    office.privacy().run_schedule().await.unwrap();
    let failed = PrivacyAlert::RunFailed {
        class: "acme.wrong",
    };
    assert!(office.bench().alerts().contains(&failed));
    for run in office.privacy().runs_to_confirm().await.unwrap() {
        office.privacy().confirm_run(run.id, BY).await.unwrap();
    }
    office.privacy().run_schedule().await.unwrap();
    let theirs = format!("privacy.request WHERE person_id = '{ANN}'");
    assert_eq!(office.bench().count(&theirs).await, 1);
    let request = request_of(&office, ANN).await;
    office.run(request).await;
    office.pass(request, WAIT).await;
    // Acme takes the rule out before the start.
    office.people.clear();
    office.restart_at(0).await;
    assert_eq!(office.run(request).await, RequestState::Withdrawn);
    office.done().await;
}

struct Claims(&'static str);

#[async_trait]
impl Part for Claims {
    fn classes(&self) -> Vec<&'static str> {
        vec![self.0]
    }
}

/// Or a deletion could begin that this app cannot finish.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn settings_that_could_not_finish_a_deletion_are_refused() {
    type Change = fn(&mut DeletionSettings);
    let office = Office::open().await;
    let wrong: [(&str, Change); 12] = [
        ("cooling off", |s| s.cooling_off_days = 15),
        ("cooling off", |s| {
            s.approval = Approval::Nobody;
            s.cooling_off_days = 2;
        }),
        ("needs its own code", |s| drop(s.parts.remove(0))),
        ("needs its own code", |s| drop(s.parts.remove(1))),
        ("needs its own code", |s| drop(s.parts.remove(2))),
        ("two parts", |s| s.parts.push(s.parts[0].clone())),
        ("two parts", |s| {
            s.parts.push(Arc::new(Claims("auth.account")))
        }),
        ("or keeps", |s| {
            s.parts.push(Arc::new(Claims("acme.left_us")))
        }),
        ("or keeps", |s| {
            s.parts.push(Arc::new(Claims("acme.nothing")))
        }),
        ("the name of", |s| s.people = vec![LEFT, LEFT]),
        ("the name of", |s| {
            s.people = vec![PeopleRule {
                name: "acme.notes",
                ..LEFT
            }];
        }),
        ("no period", |s| {
            s.people = vec![PeopleRule {
                after: Period::Months(0),
                ..LEFT
            }];
        }),
    ];
    for (expected, change) in wrong {
        let mut settings = office.settings().await;
        change(&mut settings);
        match office.privacy().allow_deletions(settings) {
            Err(StartError::Settings(problem)) => {
                assert!(problem.contains(expected), "{problem}, not {expected}");
            }
            other => panic!("{expected}: {other:?}"),
        }
    }
    let twice = office.privacy().allow_deletions(office.settings().await);
    assert!(twice.unwrap_err().to_string().contains("called before"));
    office.done().await;
}
