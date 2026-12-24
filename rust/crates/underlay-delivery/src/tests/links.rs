//! Unsubscribe links, on real Postgres.

use chrono::{TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::consent::{agreed, history};
use super::product::{
    address, bench, committed, hex, settings, started_with, Bench, ANN, BO, LINK,
};
use super::{held, settings as hash_keys};
use crate::{
    Decision, DeliveryResult, EraseKind, HashKey, KeyUse, Recipient, StopCheck, Subject,
    SubjectAddress, UnsubscribeLink, UnsubscribeSettings, UnsubscribeSettingsError,
};

const INBOX: &str = "inbox@example.com";
const NEWS: &str = "newsletter";

fn who(person: Option<Uuid>, to: &str) -> Recipient {
    match person {
        Some(person) => Recipient::person(person, Some(address(to))),
        None => Recipient::contact(address(to)),
    }
}

impl UnsubscribeLink {
    pub(super) fn token(&self) -> String {
        self.url.as_str().strip_prefix(LINK).unwrap().to_owned()
    }
}

async fn link_for(
    bench: &Bench,
    message: u128,
    who: &Recipient,
    purpose: &str,
) -> DeliveryResult<UnsubscribeLink> {
    let message = Uuid::from_u128(message);
    committed!(bench, |conn| bench
        .delivery
        .unsubscribe_link(conn, message, who, purpose))
}

/// Ann agreed and was sent the newsletter.
async fn anns_token(bench: &Bench) -> String {
    agreed(bench, Some(ANN), INBOX, NEWS, None).await;
    link_for(bench, 1, &who(Some(ANN), INBOX), NEWS)
        .await
        .unwrap()
        .token()
}

async fn stored(bench: &Bench) -> [Vec<Value>; 3] {
    [
        bench.rows("consent_record").await,
        bench.rows("suppression").await,
        bench.rows("unsubscribe_token").await,
    ]
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_link_is_the_same_for_the_same_email_and_only_its_hash_is_kept() {
    let bench = bench().await;
    let ann = who(Some(ANN), INBOX);
    let first = link_for(&bench, 1, &ann, NEWS).await.unwrap();
    let again = link_for(&bench, 1, &ann, NEWS).await.unwrap();
    assert_eq!(
        (&first.token(), first.expires_at),
        (&again.token(), again.expires_at)
    );
    assert_eq!(first.url.as_str(), format!("{LINK}{}", first.token()));
    assert_eq!(first.token().len(), 64);
    let days = (first.expires_at - Utc::now()).num_days();
    assert!((729..=730).contains(&days));
    let mut all = vec![first.token()];
    for (message, who, purpose) in [
        (2, &ann, NEWS),
        (1, &ann, "offers"),
        (1, &who(Some(BO), INBOX), NEWS),
        (1, &who(None, INBOX), NEWS),
        (1, &who(Some(ANN), "new@example.com"), NEWS),
    ] {
        all.push(
            link_for(&bench, message, who, purpose)
                .await
                .unwrap()
                .token(),
        );
    }
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), 6);

    let text = format!("{:?}", stored(&bench).await);
    for token in &all {
        assert!(!text.contains(token.as_str()));
        assert!(!token.contains(&hex(ANN.as_bytes())));
    }
    let printed = format!("{first:?} {:?}", bench.delivery.settings);
    assert!(!printed.contains(&first.token()) && !printed.contains("117, 117"));

    let service = link_for(&bench, 1, &ann, "sign_in").await.unwrap_err();
    assert_eq!(service.code(), "delivery.not_optional");
    let _ = committed!(bench, |conn| bench.delivery.start_erasure(
        conn,
        Uuid::from_u128(1),
        &Subject::person(ANN)
    ))
    .unwrap();
    let erased = link_for(&bench, 9, &ann, NEWS).await.unwrap_err();
    assert_eq!(erased.code(), "delivery.person_erased");
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn using_a_link_turns_off_one_purpose_for_one_person() {
    let bench = bench().await;
    let token = anns_token(&bench).await;
    agreed(&bench, Some(ANN), INBOX, "offers", None).await;

    // Looking changes nothing.
    let before = stored(&bench).await;
    let page = bench.delivery.read_unsubscribe_link(&token).await.unwrap();
    assert_eq!(page.purpose, NEWS);
    assert_eq!(stored(&bench).await, before);

    let done = bench.delivery.unsubscribe(&token).await.unwrap();
    assert_eq!(done, page);
    assert_eq!(
        bench.check(Some(ANN), INBOX, NEWS).await,
        StopCheck::Stopped
    );
    let other = bench.check(Some(ANN), INBOX, "offers").await;
    assert_eq!(other, StopCheck::Clear);
    let said = history(&bench, Some(ANN), INBOX).await.remove(0);
    assert_eq!(said.decision, Decision::Withdrawn);
    assert_eq!(
        (said.action.as_str(), said.place.as_str()),
        ("one_click", "email:unsubscribe_link")
    );

    // Again: she is still stopped, and the no is written down again.
    let [records, stops, tokens] = stored(&bench).await;
    bench.delivery.unsubscribe(&token).await.unwrap();
    let [records_now, stops_now, tokens_now] = stored(&bench).await;
    assert_eq!(records.len() + 1, records_now.len());
    assert_eq!(tokens, tokens_now);
    assert_eq!(stops.len(), stops_now.len());
    assert!(stops[0]["stopped_at"].as_str() < stops_now[0]["stopped_at"].as_str());

    // She agrees again, and the same link stops it again.
    agreed(&bench, Some(ANN), INBOX, NEWS, None).await;
    assert_eq!(bench.check(Some(ANN), INBOX, NEWS).await, StopCheck::Clear);
    bench.delivery.unsubscribe(&token).await.unwrap();
    assert_eq!(
        bench.check(Some(ANN), INBOX, NEWS).await,
        StopCheck::Stopped
    );

    for (token, code) in [
        ("", "delivery.token_unknown"),
        ("nothing", "delivery.token_unknown"),
        (&token[1..], "delivery.token_unknown"),
        (&token.to_uppercase(), "delivery.token_unknown"),
    ] {
        let error = bench.delivery.unsubscribe(token).await.unwrap_err();
        assert_eq!(error.code(), code);
    }
    bench
        .run("UPDATE delivery.unsubscribe_token SET expires_at = now()")
        .await;
    let before = stored(&bench).await;
    let error = bench.delivery.unsubscribe(&token).await.unwrap_err();
    assert_eq!(error.code(), "delivery.token_expired");
    assert_eq!(stored(&bench).await, before);
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_link_works_after_a_new_address_new_secrets_and_a_new_hash_key() {
    let bench = bench().await;
    let token = anns_token(&bench).await;
    // She moved, and agreed there.
    agreed(&bench, Some(ANN), "new@example.com", NEWS, None).await;
    let next = HashKey::new("address-2", KeyUse::Address, vec![b'z'; 32]).unwrap();
    let mut how = settings(0);
    how.unsubscribe = Some(UnsubscribeSettings::new(vec![b'v'; 32], LINK).unwrap());
    let new = started_with(
        bench.pool(),
        held(Some(next)),
        bench.acme.clone(),
        bench.provider.clone(),
        how,
    )
    .await
    .unwrap();
    new.promote_key("address-2").await.unwrap();
    let bench = Bench {
        delivery: new,
        ..bench
    };
    bench.delivery.unsubscribe(&token).await.unwrap();
    for (to, expected) in [
        (INBOX, StopCheck::Stopped),
        ("new@example.com", StopCheck::NoConsent),
    ] {
        assert_eq!(bench.check(Some(ANN), to, NEWS).await, expected);
    }
    bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_link_of_someone_deleted_still_stops_mail_and_brings_nothing_back() {
    for person in [Some(ANN), None] {
        let bench = bench().await;
        let now = Utc::now();
        agreed(&bench, person, INBOX, NEWS, Some(now)).await;
        let token = link_for(&bench, 1, &who(person, INBOX), NEWS)
            .await
            .unwrap()
            .token();
        let day = TimeDelta::days(1);
        let theirs = SubjectAddress::new(address(INBOX)).theirs(now - day, now + day);
        let subject = match person {
            Some(person) => Subject::person(person).with_address(theirs),
            None => Subject::contact(theirs),
        };
        let id = Uuid::from_u128(1);
        let _ = committed!(bench, |conn| bench
            .delivery
            .start_erasure(conn, id, &subject))
        .unwrap();
        for clear in [false, true] {
            if clear {
                for kind in [
                    EraseKind::Tokens,
                    EraseKind::Stops,
                    EraseKind::Consent { keep_until: None },
                ] {
                    let _ = committed!(bench, |conn| bench.delivery.erase(conn, id, kind)).unwrap();
                }
            }
            bench.run("DELETE FROM delivery.suppression").await;
            bench.delivery.unsubscribe(&token).await.unwrap();
            bench.delivery.unsubscribe(&token).await.unwrap();
            let stop = bench.rows("suppression").await;
            assert_eq!(stop.len(), 1);
            assert_eq!(stop[0]["erasure_id"], id.to_string());
            assert!(stop[0]["address"].is_null() && stop[0]["person_id"].is_null());
            assert_eq!(bench.check(None, INBOX, NEWS).await, StopCheck::Stopped);
            let records = bench.count("delivery.consent_record").await;
            assert_eq!(records, i64::from(!clear), "the one that was there");
        }
        let row = bench.rows("unsubscribe_token").await.remove(0);
        assert!(row["address"].is_null() && row["person_id"].is_null());
        assert!(row["address_hash"].is_string());
        bench.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_link_secret_is_not_a_hash_key() {
    let bench = bench().await;
    let mut how = settings(0);
    how.unsubscribe = Some(UnsubscribeSettings::new(vec![b'a'; 32], LINK).unwrap());
    let error = started_with(
        bench.pool(),
        held(None),
        bench.acme.clone(),
        bench.provider.clone(),
        how,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("also a hash key"), "{error}");
    assert_eq!(hash_keys().len(), 3);
    bench.done().await;
}

#[test]
fn bad_link_settings_are_refused() {
    use UnsubscribeSettingsError::{BadUrl, LifeTooShort, SecretTooShort};
    let new = |length, url| UnsubscribeSettings::new(vec![1; length], url);
    assert_eq!(new(31, LINK).unwrap_err(), SecretTooShort);
    for url in [
        "",
        "http://acme.example/u/",
        "https://acme.example/a b/",
        "https://acme.example",
        "https://acme.example/#",
    ] {
        assert_eq!(new(32, url).unwrap_err(), BadUrl);
    }
    let short = new(32, LINK).unwrap().lasting(TimeDelta::days(364));
    assert_eq!(short.unwrap_err(), LifeTooShort);
    new(32, LINK)
        .unwrap()
        .lasting(TimeDelta::days(365))
        .unwrap();
}

#[cfg(feature = "axum")]
mod route {
    use axum::body::Body;
    use axum::extract::{Path, Request, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::Router;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::{one_click, Delivery, DeliveryError};

    async fn page(State(delivery): State<Delivery>, Path(token): Path<String>) -> Response {
        match delivery.read_unsubscribe_link(&token).await {
            Ok(link) => format!("Stop {}?", link.purpose).into_response(),
            Err(error) => error.into_response(),
        }
    }

    async fn press(
        State(delivery): State<Delivery>,
        Path(token): Path<String>,
        request: Request,
    ) -> Result<String, DeliveryError> {
        let done = one_click(&delivery, &token, request).await?;
        Ok(format!("Stopped {}", done.purpose))
    }

    const FORM: &str = "application/x-www-form-urlencoded";
    const PARTS: &str = "multipart/form-data; boundary=xx";

    fn part(name: &str, value: &str) -> String {
        format!("--xx\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
    }

    #[tokio::test]
    #[ignore = "requires Postgres"]
    async fn only_a_post_that_asks_for_it_unsubscribes() {
        let bench = bench().await;
        let token = anns_token(&bench).await;
        let app = Router::new()
            .route("/u/{token}", get(page).post(press))
            .with_state(bench.delivery.clone());
        let send = |method: &str, token: &str, kind: &str, body: String| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(format!("/u/{token}"));
            if !kind.is_empty() {
                request = request.header("content-type", kind);
            }
            let app = app.clone();
            async move { app.oneshot(request.body(Body::from(body)).unwrap()).await }
        };
        let yes = "List-Unsubscribe=One-Click".to_owned();
        let before = stored(&bench).await;

        // A scanner opens, checks and prefetches links, and may post odd things.
        let large = format!("{yes}&more={}", "x".repeat(20_000));
        for (method, kind, body, status) in [
            ("GET", "", String::new(), 200),
            ("HEAD", "", String::new(), 200),
            ("GET", FORM, yes.clone(), 200),
            ("POST", "", String::new(), 400),
            ("POST", "", yes.clone(), 400),
            ("POST", FORM, String::new(), 400),
            ("POST", FORM, "List-Unsubscribe=Yes".into(), 400),
            ("POST", FORM, "list=One-Click".into(), 400),
            ("POST", FORM, large, 400),
            ("POST", "application/json", yes.clone(), 400),
            ("POST", PARTS, yes.clone(), 400),
            (
                "POST",
                PARTS,
                part("List-Unsubscribe", "No") + "--xx--\r\n",
                400,
            ),
            (
                "POST",
                PARTS,
                part("other", "One-Click") + "--xx--\r\n",
                400,
            ),
            ("PUT", FORM, yes.clone(), 405),
        ] {
            let reply = send(method, &token, kind, body).await.unwrap();
            assert_eq!(reply.status(), status, "{method} {kind}");
        }
        assert_eq!(stored(&bench).await, before);

        // What a mail provider posts, in both encodings, and what the page's form does.
        let both = part("csrf", "1") + &part("List-Unsubscribe", "One-Click") + "--xx--\r\n";
        for (kind, body) in [
            (FORM, yes.clone()),
            (PARTS, both),
            (FORM, format!("from=page&{yes}")),
            ("Application/X-WWW-Form-Urlencoded", yes.clone()),
        ] {
            agreed(&bench, Some(ANN), INBOX, NEWS, None).await;
            let reply = send("POST", &token, kind, body).await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK, "no redirect");
            assert!(reply.headers().get("set-cookie").is_none());
            let text = reply.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(&text[..], b"Stopped newsletter");
            let check = bench.check(Some(ANN), INBOX, NEWS).await;
            assert_eq!(check, StopCheck::Stopped);
        }

        for method in ["GET", "POST"] {
            let reply = send(method, "nothing", FORM, yes.clone()).await.unwrap();
            assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        }
        bench
            .run("UPDATE delivery.unsubscribe_token SET expires_at = now()")
            .await;
        for method in ["GET", "POST"] {
            let reply = send(method, &token, FORM, yes.clone()).await.unwrap();
            assert_eq!(reply.status(), StatusCode::GONE);
        }

        // It became service mail. That is a plain answer to a person, and to a mail provider
        // one that says neither "try again" nor "done".
        bench
            .run(
                "UPDATE delivery.unsubscribe_token SET expires_at = now() + interval '1 day';
                 UPDATE delivery.purpose SET kind = 'service', rule = NULL
                 WHERE key = 'newsletter'",
            )
            .await;
        let before = stored(&bench).await;
        for erased in [false, true] {
            if erased {
                bench
                    .run(
                        "INSERT INTO delivery.erasure (id, person_id, started_at)
                         SELECT id, person_id, now() FROM delivery.unsubscribe_token;
                         UPDATE delivery.unsubscribe_token SET erasure_id = id",
                    )
                    .await;
            }
            for method in ["GET", "POST"] {
                let reply = send(method, &token, FORM, yes.clone()).await.unwrap();
                assert_eq!(reply.status(), StatusCode::GONE);
            }
            let read = bench.delivery.read_unsubscribe_link(&token).await;
            let used = bench.delivery.unsubscribe(&token).await;
            for answer in [read, used] {
                assert_eq!(answer.unwrap_err().code(), "delivery.not_optional");
            }
        }
        let after = stored(&bench).await;
        assert_eq!(after[..2], before[..2], "nothing was turned off");
        bench.done().await;
    }
}
