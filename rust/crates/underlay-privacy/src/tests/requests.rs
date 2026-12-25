//! Asking, proving who asks, building and fetching the file, and when the file goes.

use std::future::Future;
use std::task::Poll;

use async_trait::async_trait;
use sqlx::PgConnection;
use underlay_auth::accounts::{
    AccountProduct, AccountSettings, Accounts, Action, AuthOutcome, Caller, DeviceKind,
    EmailFactor, FactorSetup, NewSession, ProductRefusal, ProvedIdentity, SecondFactor,
    SignInPolicy, SignInProofs, StatedProof,
};
use underlay_auth::jwt::{JwtConfig, JwtService};
use underlay_auth::AuthResult;
use uuid::Uuid;

use super::bench::{Bench, Storage, BY};
use super::exports::{proved, unzip, ANN, BOB};
use crate::{
    ExportLink, Identity, KnownAs, KnownAsKind, NewRequest, PrivacyAlert, PrivacyError,
    PrivacyResult, Proved, RequestKind, RequestState, RequestStatus,
};

use RequestKind::{Deletion, Export};

pub(super) struct Members;

#[async_trait]
impl AccountProduct for Members {
    type SignUp = ();

    async fn roles(&self, _: &mut PgConnection, _: underlay_core::Uuid) -> AuthResult<Vec<String>> {
        Ok(vec!["member".into()])
    }

    fn policy_for(&self, _: &str) -> Option<SignInPolicy> {
        Some(SignInPolicy {
            second_factor: SecondFactor::WhenEnrolled,
            factor_setup: FactorSetup::AnyTime,
            email_as_second_factor: EmailFactor::Always,
            password: true,
            ..SignInPolicy::default()
        })
    }

    async fn may_create(
        &self,
        _: &mut PgConnection,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> Result<(), ProductRefusal> {
        unreachable!("no account is created")
    }

    async fn created(
        &self,
        _: &mut PgConnection,
        _: underlay_core::Uuid,
        _: &ProvedIdentity,
        _: Option<&()>,
    ) -> AuthResult<()> {
        unreachable!("no account is created")
    }
}

/// The app, with Ann, Bob and a colleague who can each sign in.
pub(super) struct Desk {
    pub(super) bench: Bench,
    accounts: &'static Accounts<Members>,
}

pub(super) async fn desk() -> Desk {
    let bench = super::exports::bench().await;
    bench
        .run(format!(
            "INSERT INTO auth.users (id, email, status) VALUES ('{BY}', 'by@example.com', 'active');
             INSERT INTO acme.note (person_id, words, written_at) VALUES
                 ('{ANN}', 'ann-words', now()), ('{BOB}', 'bob-words', now());
             INSERT INTO acme.note (address, words, written_at)
                 VALUES ('desk@example.com', 'desk-words', '2025-02-15Z');"
        ))
        .await;
    Desk::on(bench).await
}

impl Desk {
    /// Everyone there has a password.
    pub(super) async fn on(bench: Bench) -> Self {
        bench
            .run(
                "INSERT INTO auth.credential (id, user_id, type, secret_encrypted, metadata)
                 SELECT gen_random_uuid(), id, 'password', 'x', '{}' FROM auth.users",
            )
            .await;
        let (config, _) = JwtConfig::generate().unwrap();
        let jwt = JwtService::new(config).unwrap();
        let pool = bench.pool().clone();
        let accounts = Accounts::new(pool, jwt, Members, AccountSettings::new()).unwrap();
        let accounts = Box::leak(Box::new(accounts));
        Desk { bench, accounts }
    }

    async fn version(&self, account: Uuid) -> i32 {
        sqlx::query_scalar("SELECT security_version FROM auth.users WHERE id = $1")
            .bind(account)
            .fetch_one(self.bench.pool())
            .await
            .unwrap()
    }

    pub(super) async fn sign_in(&self, account: Uuid) -> Uuid {
        let new = NewSession {
            caller: Caller {
                request_id: "r".into(),
                ip: None,
                user_agent: None,
                origin: None,
                device: DeviceKind::Personal,
            },
            account: account.into(),
            security_version: Some(self.version(account).await),
            proofs: SignInProofs::Password { second: None },
            second_factor_requested: false,
            auth_outcome: AuthOutcome::Signin,
        };
        let tx = self.accounts.begin().await.unwrap();
        let signed_in = self.accounts.start_session(tx, new).await.unwrap();
        signed_in.session.into()
    }

    pub(super) async fn prove(
        &self,
        account: Uuid,
        kind: RequestKind,
        target: Option<Uuid>,
    ) -> Proved<'static, Members> {
        let session = self.sign_in(account).await;
        let (purpose, target) = (kind.purpose(), target.map(|id| id.to_string()));
        let action = Action {
            account: account.into(),
            session: session.into(),
            purpose: &purpose,
            target: target.as_deref(),
        };
        let version = Some(self.version(account).await);
        let mut tx = self.bench.pool().begin().await.unwrap();
        let how = StatedProof::Password;
        let given = self.accounts.give_proof(&mut tx, &action, version, how);
        let proof = given.await.unwrap().id.into();
        tx.commit().await.unwrap();
        Proved {
            accounts: self.accounts,
            account,
            session,
            proof,
        }
    }

    pub(super) async fn ask_with(
        &self,
        kind: RequestKind,
        who: &Proved<'_, Members>,
    ) -> PrivacyResult<RequestStatus> {
        let mut tx = self.bench.pool().begin().await.unwrap();
        let asked = self.bench.privacy.ask(&mut tx, kind, who).await?;
        tx.commit().await.unwrap();
        Ok(asked)
    }

    pub(super) async fn ask(
        &self,
        kind: RequestKind,
        account: Uuid,
    ) -> PrivacyResult<RequestStatus> {
        let who = self.prove(account, kind, None).await;
        self.ask_with(kind, &who).await
    }

    /// Ann asks, and her file is built.
    pub(super) async fn ready(&self) -> Uuid {
        let request = self.ask(Export, ANN).await.unwrap().id;
        self.bench.privacy.build_export(request).await.unwrap();
        request
    }

    pub(super) async fn open(&self, account: Uuid, request: Uuid) -> PrivacyResult<ExportLink> {
        let who = self.prove(account, Export, Some(request)).await;
        self.bench.privacy.open_export(&who, request).await
    }

    pub(super) async fn state(&self, request: Uuid) -> RequestStatus {
        self.bench.privacy.request_status(request).await.unwrap()
    }

    /// The watch, once every dropped file has waited out the settling time.
    pub(super) async fn settle(&self) {
        self.bench.privacy.watch().await.unwrap();
        let wait = "UPDATE privacy.file_removal SET created_at = created_at - interval '2 hours'";
        self.bench.run(wait).await;
        self.bench.privacy.watch().await.unwrap();
        assert_eq!(self.bench.count("privacy.file_removal").await, 0);
    }

    fn told(&self) -> Vec<(Uuid, Uuid, bool)> {
        let told = std::mem::take(&mut *self.bench.told.all.lock().unwrap());
        { told.into_iter() }
            .map(|one| (one.request, one.account, one.for_staff))
            .collect()
    }

    /// What is in the file behind a link.
    fn words(&self, link: &ExportLink) -> String {
        let bytes = self.bench.exports.files.lock().unwrap()[&link.url].clone();
        unzip(bytes).into_values().collect()
    }
}

pub(super) fn code<T>(result: PrivacyResult<T>) -> &'static str {
    result.err().expect("it is refused").code()
}

const BAD_PROOF: &str = "auth.sensitive_action.proof_invalid";

/// Staff save a request for the owner of an old mailbox, who has no account.
pub(super) fn nameless(known_as: Vec<KnownAs>) -> NewRequest {
    NewRequest {
        kind: Export,
        person: None,
        known_as,
        received_at: super::exports::time("2026-01-01"),
        by: BY,
    }
}

fn identity(known_as: Vec<KnownAs>, reader: Option<Uuid>) -> Identity {
    Identity {
        method: "phone_call".into(),
        known_as,
        reader,
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn someone_asks_is_told_and_fetches_their_own_file() {
    let desk = desk().await;
    let asked = desk.ask(Export, ANN).await.unwrap();
    assert_eq!(
        (asked.state, asked.file_until),
        (RequestState::Checked, None)
    );
    assert_eq!((asked.due_at - asked.received_at).num_days(), 30);
    let job = format!(
        "platform.job WHERE job_type = 'privacy.export' AND status = 'pending'
             AND payload = '{{\"request\": \"{}\"}}'",
        asked.id
    );
    assert_eq!(desk.bench.count(&job).await, 1);
    // Not ready, so not there.
    assert_eq!(code(desk.open(ANN, asked.id).await), "privacy.not_found");

    desk.bench.privacy.build_export(asked.id).await.unwrap();
    assert_eq!(desk.told(), [(asked.id, ANN, false)]);
    let done = desk.state(asked.id).await;
    assert_eq!(done.state, RequestState::Done);
    let days = done.file_until.unwrap() - done.closed_at.unwrap();
    assert_eq!(days.num_days(), 7);
    let link = desk.open(ANN, asked.id).await.unwrap();
    let left = link.expires_at - chrono::Utc::now();
    assert!(left.num_seconds() > 200 && left.num_seconds() <= 300);
    let words = desk.words(&link);
    assert!(words.contains("ann-words") && !words.contains("bob-words"));

    // Done again, the job changes nothing.
    desk.bench.privacy.build_export(asked.id).await.unwrap();
    assert_eq!(desk.told(), []);
    assert_eq!(desk.bench.exports.names(), [link.url]);
    // Each step is audited, and none says who the person is.
    let steps = "SELECT string_agg(action || coalesce(':' || (details ->> 'by'), ''), ' '
             ORDER BY occurred_at, action) FROM acme.audit_log WHERE resource_id = $1";
    let steps: String = sqlx::query_scalar(steps)
        .bind(asked.id)
        .fetch_one(desk.bench.pool())
        .await
        .unwrap();
    assert_eq!(
        steps,
        "privacy.request_received:person privacy.export_started:app \
         privacy.export_ready:app privacy.export_opened:person"
    );
    let named = format!("acme.audit_log a WHERE a::text ~ '{ANN}|ann@|privacy-exports'");
    assert_eq!(desk.bench.count(&named).await, 0);
    let named = format!("platform.job j WHERE j::text ~ '{ANN}|ann@|privacy-exports'");
    assert_eq!(desk.bench.count(&named).await, 0);
    desk.bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn nobody_else_gets_the_file() {
    let desk = desk().await;
    let request = desk.ready().await;
    let privacy = &desk.bench.privacy;
    // Bob, and staff, with good proofs of their own.
    for other in [BOB, BY] {
        assert_eq!(code(desk.open(other, request).await), "privacy.not_found");
    }
    // Proofs for something else.
    for (kind, target) in [
        (Export, None),
        (Export, Some(BOB)),
        (Deletion, Some(request)),
    ] {
        let who = desk.prove(ANN, kind, target).await;
        assert_eq!(code(privacy.open_export(&who, request).await), BAD_PROOF);
    }
    // Ann's proof, in the hands of Bob or in another session of hers.
    let anns = desk.prove(ANN, Export, Some(request)).await;
    let mut stolen = desk.prove(BOB, Export, Some(request)).await;
    stolen.proof = anns.proof;
    assert_eq!(code(privacy.open_export(&stolen, request).await), BAD_PROOF);
    let session = desk.sign_in(ANN).await;
    let moved = Proved { session, ..anns };
    assert_eq!(code(privacy.open_export(&moved, request).await), BAD_PROOF);
    // None of those spent it, and it works once.
    let anns = Proved {
        session: anns.session,
        ..moved
    };
    privacy.open_export(&anns, request).await.unwrap();
    assert_eq!(code(privacy.open_export(&anns, request).await), BAD_PROOF);
    // Two at once get one link.
    let anns = desk.prove(ANN, Export, Some(request)).await;
    let (one, two) = tokio::join!(
        privacy.open_export(&anns, request),
        privacy.open_export(&anns, request)
    );
    assert!(one.is_ok() != two.is_ok());

    // Signed out since, then suspended, then closed.
    for change in [
        "UPDATE auth.session SET is_active = FALSE, status = 'revoked', revoked_at = now()",
        "UPDATE auth.users SET status = 'suspended'",
        "UPDATE auth.users SET status = 'deleted'",
    ] {
        desk.bench
            .run("UPDATE auth.users SET status = 'active'")
            .await;
        let anns = desk.prove(ANN, Export, Some(request)).await;
        desk.bench.run(change).await;
        let refused = code(privacy.open_export(&anns, request).await);
        assert!(refused.starts_with("auth."), "{change}: {refused}");
    }
    desk.bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn asking_takes_a_fresh_proof_for_that_and_one_request_at_a_time() {
    let desk = desk().await;
    let wrong = desk.prove(ANN, Deletion, None).await;
    assert_eq!(code(desk.ask_with(Export, &wrong).await), BAD_PROOF);
    let wrong = desk.prove(ANN, Export, Some(ANN)).await;
    assert_eq!(code(desk.ask_with(Export, &wrong).await), BAD_PROOF);
    assert_eq!(desk.bench.count("privacy.request").await, 0);

    // Two at once, with two proofs.
    let (one, two) = tokio::join!(desk.ask(Export, ANN), desk.ask(Export, ANN));
    let (first, second) = if one.is_ok() { (one, two) } else { (two, one) };
    let first = first.unwrap();
    assert!(matches!(second, Err(PrivacyError::AlreadyAsked(id)) if id == first.id));
    // The refused proof was not spent.
    let who = desk.prove(ANN, Export, None).await;
    let refused = desk.ask_with(Export, &who).await;
    assert!(matches!(refused, Err(PrivacyError::AlreadyAsked(_))));
    let withdrawn = desk.bench.privacy.withdraw(first.id, ANN).await.unwrap();
    assert_eq!(withdrawn.state, RequestState::Withdrawn);
    desk.ask_with(Export, &who).await.unwrap();
    assert_eq!(code(desk.ask_with(Export, &who).await), BAD_PROOF);

    // A deletion is another kind. It waits, and nothing is built or cleared.
    let deletion = desk.ask(Deletion, ANN).await.unwrap();
    desk.bench.privacy.build_export(deletion.id).await.unwrap();
    desk.settle().await;
    assert_eq!(desk.state(deletion.id).await.state, RequestState::Checked);
    assert_eq!(desk.bench.count("acme.note").await, 3);
    let closed = desk.bench.privacy.withdraw(deletion.id, ANN).await.unwrap();
    assert_eq!(closed.state, RequestState::Withdrawn);
    desk.bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn staff_ask_for_someone_with_no_account_and_one_reader_gets_the_file() {
    let desk = desk().await;
    let privacy = &desk.bench.privacy;
    let window = Some(("2025-02-01", "2025-03-01"));
    let claimed = KnownAs::new(KnownAsKind::Address, "desk@example.com");
    let asked = privacy.ask_for(nameless(vec![claimed])).await.unwrap();
    assert_eq!(asked.state, RequestState::Received);
    assert_eq!(asked.received_at, super::exports::time("2026-01-01"));
    // Nothing is built on somebody's word.
    privacy.build_export(asked.id).await.unwrap();
    assert_eq!(desk.bench.count("platform.job").await, 0);
    assert_eq!(desk.state(asked.id).await.state, RequestState::Received);

    let confirm = async |version, identity| {
        let sent = privacy.confirm_identity(asked.id, version, BY, identity);
        sent.await
    };
    let known = || vec![proved("desk@example.com", window)];
    // The address is not proved. No reader. No method.
    assert_eq!(
        code(confirm(0, identity(vec![], Some(BY))).await),
        "privacy.invalid"
    );
    assert_eq!(
        code(confirm(0, identity(known(), None)).await),
        "privacy.invalid"
    );
    let mut no_method = identity(known(), Some(BY));
    no_method.method = " ".into();
    assert_eq!(code(confirm(0, no_method).await), "privacy.invalid");
    assert_eq!(
        code(confirm(7, identity(known(), Some(BY))).await),
        "privacy.stale"
    );
    let checked = confirm(0, identity(known(), Some(BY))).await.unwrap();
    assert_eq!((checked.state, checked.version), (RequestState::Checked, 1));
    // Repeating it, even with another reader, changes nothing.
    assert_eq!(
        confirm(0, identity(known(), Some(BOB))).await.unwrap(),
        checked
    );
    assert_eq!(desk.bench.count("platform.job").await, 1);
    let details = privacy.open_request(asked.id, BY).await.unwrap();
    assert_eq!(details.reader_id, Some(BY));
    assert!(details.known_as.unwrap() == known());

    privacy.build_export(asked.id).await.unwrap();
    assert_eq!(desk.told(), [(asked.id, BY, true)]);
    for other in [ANN, BOB] {
        assert_eq!(code(desk.open(other, asked.id).await), "privacy.not_found");
    }
    let link = desk.open(BY, asked.id).await.unwrap();
    let words = desk.words(&link);
    assert!(words.contains("desk-words"));
    assert!(!words.contains("ann-words") && !words.contains("bob-words"));
    let audited = format!(
        "acme.audit_log WHERE user_id = '{BY}' AND action = ANY(ARRAY[
        'privacy.request_received', 'privacy.identity_confirmed', 'privacy.request_opened',
        'privacy.export_opened'])"
    );
    assert_eq!(desk.bench.count(&audited).await, 4);
    let named = "acme.audit_log a WHERE a::text ~ 'desk@'";
    assert_eq!(desk.bench.count(named).await, 0);
    desk.bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_request_that_says_something_impossible_is_not_saved() {
    let desk = desk().await;
    let privacy = &desk.bench.privacy;
    let address = |window| proved("desk@example.com", window);
    let half = KnownAs {
        to: None,
        ..address(Some(("2025-02-01", "2025-03-01")))
    };
    let unproved = KnownAs {
        proved_at: None,
        ..address(Some(("2025-02-01", "2025-03-01")))
    };
    for known_as in [
        vec![],
        vec![KnownAs::new(KnownAsKind::Address, " ")],
        vec![half],
        vec![unproved],
        vec![address(Some(("2025-03-01", "2025-02-01")))],
        // Nobody can vouch for the future.
        vec![address(Some(("2025-02-01", "2999-01-01")))],
    ] {
        assert_eq!(
            code(privacy.ask_for(nameless(known_as)).await),
            "privacy.invalid"
        );
    }
    let mut later = nameless(vec![address(None)]);
    later.received_at = super::exports::time("2999-01-01");
    assert_eq!(code(privacy.ask_for(later).await), "privacy.invalid");
    let for_person = |person| NewRequest {
        person: Some(person),
        ..nameless(vec![])
    };
    let nobody = privacy.ask_for(for_person(Uuid::from_u128(9))).await;
    assert_eq!(code(nobody), "privacy.person_gone");
    desk.bench
        .run(format!(
            "UPDATE auth.users SET status = 'deleted' WHERE id = '{BOB}'"
        ))
        .await;
    let closed = privacy.ask_for(for_person(BOB)).await;
    assert_eq!(code(closed), "privacy.person_gone");
    assert_eq!(desk.bench.count("privacy.request").await, 0);

    // Someone with an account fetches it themselves, so it takes no reader.
    let anns = privacy.ask_for(for_person(ANN)).await.unwrap();
    let again = privacy.ask_for(for_person(ANN)).await;
    assert!(matches!(again, Err(PrivacyError::AlreadyAsked(id)) if id == anns.id));
    let with_reader = privacy.confirm_identity(anns.id, 0, BY, identity(vec![], Some(BY)));
    assert_eq!(code(with_reader.await), "privacy.invalid");
    let checked = privacy.confirm_identity(anns.id, 0, BY, identity(vec![], None));
    checked.await.unwrap();
    privacy.build_export(anns.id).await.unwrap();
    assert_eq!(code(desk.open(BY, anns.id).await), "privacy.not_found");
    desk.open(ANN, anns.id).await.unwrap();
    desk.bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn only_the_person_withdraws_and_staff_refuse_what_they_have_seen() {
    let desk = desk().await;
    let privacy = &desk.bench.privacy;
    let asked = desk.ask(Export, ANN).await.unwrap().id;
    assert_eq!(
        code(privacy.withdraw(asked, BOB).await),
        "privacy.not_found"
    );
    let missing = privacy.withdraw(BOB, BOB).await;
    assert_eq!(code(missing), "privacy.not_found");
    assert_eq!(
        code(privacy.refuse(asked, 9, BY, "not_them").await),
        "privacy.stale"
    );
    assert_eq!(
        code(privacy.refuse(asked, 0, BY, " ").await),
        "privacy.reason_missing"
    );
    let open = privacy.open_requests().await.unwrap();
    assert_eq!(open, [desk.state(asked).await]);
    let refused = privacy.refuse(asked, 0, BY, "not_them").await.unwrap();
    assert_eq!(refused.state, RequestState::Refused);
    // Either of them again.
    assert_eq!(
        privacy.refuse(asked, 0, BY, "other").await.unwrap(),
        refused
    );
    assert_eq!(privacy.withdraw(asked, ANN).await.unwrap(), refused);
    assert!(privacy.open_requests().await.unwrap().is_empty());
    privacy.build_export(asked).await.unwrap();
    assert!(desk.told().is_empty() && desk.bench.exports.names().is_empty());
    desk.bench.done().await;
}

/// Storage refuses, hangs, or stores the file and says nothing. Then nobody can be told.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_upload_that_fails_leaves_nothing_and_is_tried_again() {
    let desk = desk().await;
    let request = desk.ask(Export, ANN).await.unwrap().id;
    let exports = &desk.bench.exports;
    for storage in [Storage::Fails, Storage::Hangs, Storage::LosesAnswers] {
        exports.does(storage);
        let failed = desk.bench.privacy.build_export(request).await;
        assert_eq!(code(failed), "privacy.storage_failed");
        assert_eq!(desk.state(request).await.state, RequestState::Running);
        let refused = desk.open(ANN, request).await;
        assert_eq!(code(refused), "privacy.not_found");
    }
    // The same alert again within the hour would tell nobody more.
    assert_eq!(desk.bench.alerts(), [PrivacyAlert::ExportFailed(request)]);
    exports.does(Storage::Works);
    *desk.bench.told.fails.lock().unwrap() = true;
    let failed = desk.bench.privacy.build_export(request).await;
    assert_eq!(code(failed), "privacy.not_told");
    assert_eq!(exports.names().len(), 2);
    let live = "privacy.export_file WHERE deleted_at IS NULL";
    assert_eq!(desk.bench.count(live).await, 0);

    *desk.bench.told.fails.lock().unwrap() = false;
    desk.bench.privacy.build_export(request).await.unwrap();
    assert_eq!(desk.told().len(), 1);
    desk.settle().await;
    let link = desk.open(ANN, request).await.unwrap();
    assert_eq!(exports.names(), [link.url]);

    // No link is made, and the proof is spent.
    for storage in [Storage::Fails, Storage::Hangs] {
        exports.does(storage);
        let failed = desk.open(ANN, request).await;
        assert_eq!(code(failed), "privacy.storage_failed");
    }
    desk.bench.done().await;
}

/// Run it until it has waited `times` times, then drop it, as a crash would.
pub(super) async fn crash_after<F: Future>(times: usize, work: F) -> Option<F::Output> {
    let mut work = std::pin::pin!(work);
    let mut waits = 0;
    std::future::poll_fn(|context| match work.as_mut().poll(context) {
        Poll::Ready(done) => Poll::Ready(Some(done)),
        Poll::Pending if waits == times => Poll::Ready(None),
        Poll::Pending => {
            waits += 1;
            Poll::Pending
        }
    })
    .await
}

/// A crash at every other point where the build waits for something.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_crash_anywhere_in_a_build_leaves_no_file_behind() {
    let desk = desk().await;
    let mut finished = 0;
    let mut stops = 0;
    // Once it can finish, a crash is only a repeat.
    while finished < 2 {
        let request = desk.ask(Export, ANN).await.unwrap().id;
        let build = desk.bench.privacy.build_export(request);
        if crash_after(stops, build).await.is_some() {
            finished += 1;
        }
        // Crashed for good, and withdrawn, or tried again.
        if stops % 4 == 0 {
            desk.bench.privacy.withdraw(request, ANN).await.unwrap();
        } else {
            desk.bench.privacy.build_export(request).await.unwrap();
            assert_eq!(desk.state(request).await.state, RequestState::Done);
        }
        stops += 2;
    }
    assert!(stops > 40, "only {stops}");
    desk.settle().await;
    let named: Vec<String> = sqlx::query_scalar(
        "SELECT storage_key FROM privacy.export_file WHERE deleted_at IS NULL ORDER BY 1",
    )
    .fetch_all(desk.bench.pool())
    .await
    .unwrap();
    assert_eq!(desk.bench.exports.names(), named);
    let half = "privacy.export_file WHERE deleted_at IS NULL AND ready_at IS NULL";
    assert_eq!(desk.bench.count(half).await, 0);
    let ready = "privacy.request WHERE state = 'done'";
    assert_eq!(desk.bench.count(ready).await as usize, named.len());
    desk.bench.done().await;
}

/// Each change comes while the file is on its way to storage.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn what_happens_during_an_upload_counts() {
    for change in ["withdrawn", "refused", "closed", "restored", "shut"] {
        let mut desk = desk().await;
        let request = desk.ask(Export, ANN).await.unwrap().id;
        desk.bench.exports.does(Storage::Hangs);
        let privacy = desk.bench.privacy.clone();
        let building = tokio::spawn(async move { privacy.build_export(request).await });
        let sending = "privacy.export_file WHERE deleted_at IS NULL";
        while desk.bench.count(sending).await == 0 {
            tokio::task::yield_now().await;
        }
        // The next call stores the file, and this one never answers.
        let live = "SELECT storage_key FROM privacy.export_file";
        let key: String = sqlx::query_scalar(live)
            .fetch_one(desk.bench.pool())
            .await
            .unwrap();
        desk.bench.exports.save(&key, b"late");
        desk.bench.exports.does(Storage::Works);
        let privacy = desk.bench.privacy.clone();
        match change {
            "withdrawn" => drop(privacy.withdraw(request, ANN).await.unwrap()),
            "refused" => drop(privacy.refuse(request, 1, BY, "not_them").await.unwrap()),
            "closed" => {
                let close = "UPDATE auth.users SET status = 'deleted'";
                desk.bench.run(close).await;
            }
            _ => {
                desk.bench.restart_at(1).await;
                if change == "restored" {
                    desk.bench.privacy.restore(BY).await.unwrap();
                }
            }
        }
        let _ = building.await.unwrap();
        if change == "shut" {
            // Nothing is handed out, or built, until the restore is done.
            let who = desk.prove(ANN, Export, Some(request)).await;
            let refused = desk.bench.privacy.open_export(&who, request).await;
            assert_eq!(code(refused), "privacy.restoring");
            let refused = desk.bench.privacy.build_export(request).await;
            assert_eq!(code(refused), "privacy.restoring");
            desk.bench.privacy.restore(BY).await.unwrap();
        }
        desk.bench.privacy.build_export(request).await.unwrap();
        desk.settle().await;
        assert!(desk.bench.exports.names().is_empty(), "{change}");
        assert!(desk.told().is_empty(), "{change}");
        assert!(desk.state(request).await.closed_at.is_some(), "{change}");
        desk.bench.done().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Postgres"]
async fn several_builders_at_once_leave_one_file() {
    let desk = desk().await;
    for _ in 0..5 {
        let request = desk.ask(Export, ANN).await.unwrap().id;
        let mut tasks = tokio::task::JoinSet::new();
        for n in 0..6 {
            let privacy = desk.bench.privacy.clone();
            tasks.spawn(async move {
                if n < 4 {
                    privacy.build_export(request).await
                } else {
                    privacy.watch().await
                }
            });
        }
        while let Some(done) = tasks.join_next().await {
            done.unwrap().unwrap();
        }
        desk.bench.privacy.build_export(request).await.unwrap();
        assert_eq!(desk.told().len(), 1);
        desk.settle().await;
        let link = desk.open(ANN, request).await.unwrap();
        assert!(desk.words(&link).contains("ann-words"));
    }
    assert_eq!(desk.bench.exports.names().len(), 5);
    desk.bench.done().await;
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_file_goes_after_a_week_or_with_its_account() {
    let desk = desk().await;
    let old = desk.ready().await;
    // It ends at its time, whether or not the watch has run.
    let soon = "UPDATE privacy.export_file SET expires_at = now() + interval '20 seconds'";
    desk.bench.run(soon).await;
    let link = desk.open(ANN, old).await.unwrap();
    assert!((link.expires_at - chrono::Utc::now()).num_seconds() <= 20);
    desk.settle().await;
    assert_eq!(desk.bench.exports.names().len(), 1);
    desk.bench
        .run("UPDATE privacy.export_file SET expires_at = now()")
        .await;
    assert_eq!(code(desk.open(ANN, old).await), "privacy.not_found");
    assert_eq!(desk.state(old).await.file_until, None);
    desk.settle().await;
    assert!(desk.bench.exports.names().is_empty());

    let request = desk.ready().await;
    assert_eq!(desk.bench.exports.names().len(), 1);
    let close = format!("UPDATE auth.users SET status = 'deleted' WHERE id = '{ANN}'");
    desk.bench.run(close).await;
    desk.settle().await;
    assert!(desk.bench.exports.names().is_empty());
    assert_eq!(desk.state(request).await.file_until, None);
    desk.bench.done().await;
}

/// The backup has a file that was refused since, and one still being built.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn a_restored_backup_brings_no_file_back() {
    for without_log in [false, true] {
        let mut desk = desk().await;
        let built = desk.ready().await;
        let running = desk.ask(Export, BOB).await.unwrap().id;
        let deletion = desk.ask(Deletion, BOB).await.unwrap().id;
        let waiting = nameless(vec![KnownAs::new(KnownAsKind::Address, "a@example.com")]);
        let waiting = desk.bench.privacy.ask_for(waiting).await.unwrap().id;
        let who = desk.prove(ANN, Export, Some(built)).await;
        desk.bench.restart_at(1).await;
        let privacy = &desk.bench.privacy;
        assert_eq!(
            code(privacy.open_export(&who, built).await),
            "privacy.restoring"
        );
        assert_eq!(
            code(privacy.request_status(built).await),
            "privacy.restoring"
        );
        assert_eq!(
            code(privacy.open_request(built, BY).await),
            "privacy.restoring"
        );
        assert_eq!(
            code(privacy.withdraw(running, BOB).await),
            "privacy.restoring"
        );
        let asking = desk.ask(Export, ANN).await;
        assert_eq!(code(asking), "privacy.restoring");
        if without_log {
            desk.bench.log.does(Storage::Fails);
            privacy.open_without_log(BY, "log_lost").await.unwrap();
        } else {
            privacy.restore(BY).await.unwrap();
        }
        assert_eq!(
            code(privacy.open_export(&who, built).await),
            "privacy.not_found"
        );
        assert_eq!(desk.state(running).await.state, RequestState::Withdrawn);
        assert_eq!(desk.state(waiting).await.state, RequestState::Received);
        assert_eq!(desk.state(deletion).await.state, RequestState::Checked);
        let closed =
            format!("acme.audit_log WHERE details -> 'exports_closed' = '[\"{running}\"]'");
        assert_eq!(desk.bench.count(&closed).await, 1);
        privacy.build_export(running).await.unwrap();
        desk.bench.log.does(Storage::Works);
        if !without_log {
            desk.settle().await;
            assert!(desk.bench.exports.names().is_empty());
        }
        // They can ask again.
        desk.ask(Export, BOB).await.unwrap();
        desk.bench.done().await;
    }
}

#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_watch_makes_a_lost_job_again_and_says_what_is_due() {
    let desk = desk().await;
    let request = desk.ask(Export, ANN).await.unwrap().id;
    let jobs = "platform.job WHERE job_type = 'privacy.export' AND status = 'pending'";
    desk.bench.privacy.watch().await.unwrap();
    assert_eq!(desk.bench.count(jobs).await, 1);
    let give_up = "UPDATE platform.job SET status = 'failed', finished_at = now()";
    desk.bench.run(give_up).await;
    desk.bench.privacy.watch().await.unwrap();
    assert_eq!(desk.bench.count(jobs).await, 0, "it only just failed");
    desk.bench
        .run("UPDATE platform.job SET created_at = now() - interval '2 hours'")
        .await;
    let watch = || desk.bench.privacy.watch();
    let (one, two) = tokio::join!(watch(), watch());
    one.and(two).unwrap();
    assert_eq!(desk.bench.count(jobs).await, 1);
    assert_eq!(desk.bench.alerts(), []);
    desk.bench
        .run("UPDATE privacy.request SET due_at = now() + interval '6 days'")
        .await;
    desk.bench.privacy.watch().await.unwrap();
    assert_eq!(desk.bench.alerts(), [PrivacyAlert::RequestDue(request)]);
    desk.bench.done().await;
}

/// It is withdrawn while the watch waits to lock it.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn the_watch_makes_no_job_for_a_request_that_just_closed() {
    let desk = desk().await;
    let request = desk.ask(Export, ANN).await.unwrap().id;
    desk.bench.run("DELETE FROM platform.job").await;
    let mut tx = desk.bench.pool().begin().await.unwrap();
    sqlx::query(
        "UPDATE privacy.request SET state = 'withdrawn', closed_at = now(),
             close_reason = 'withdrawn' WHERE id = $1",
    )
    .bind(request)
    .execute(&mut *tx)
    .await
    .unwrap();
    let close = async {
        let waits = "pg_stat_activity WHERE datname = current_database()
            AND wait_event_type = 'Lock'";
        while desk.bench.count(waits).await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tx.commit().await.unwrap();
    };
    let (watched, ()) = tokio::join!(desk.bench.privacy.watch(), close);
    watched.unwrap();
    assert_eq!(desk.bench.count("platform.job").await, 0);
    desk.bench.done().await;
}

/// Nothing goes out while a column is not classified. It is built once it is.
#[tokio::test]
#[ignore = "requires Postgres"]
async fn an_export_waits_for_the_register() {
    let desk = desk().await;
    let request = desk.ask(Export, ANN).await.unwrap().id;
    desk.bench
        .run("ALTER TABLE acme.note ADD COLUMN doctor TEXT")
        .await;
    let refused = desk.bench.privacy.build_export(request).await;
    assert_eq!(code(refused), "privacy.paused");
    assert_eq!(desk.state(request).await.state, RequestState::Running);
    desk.bench
        .run("ALTER TABLE acme.note DROP COLUMN doctor")
        .await;
    desk.bench.privacy.build_export(request).await.unwrap();
    desk.open(ANN, request).await.unwrap();
    desk.bench.done().await;
}
