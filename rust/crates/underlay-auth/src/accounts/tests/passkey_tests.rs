//! Postgres tests for passkeys, with a device in software that makes real signatures.
//! `#[ignore]`d by default:
//!
//! ```bash
//! effigy rust:test:db -- -p underlay-auth accounts::passkey_tests::
//! ```

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use underlay_core::secret::HmacSecret;
use underlay_core::{RawUuid, Uuid};
use webauthn_rs::prelude::{PublicKeyCredential, RegisterPublicKeyCredential};

use super::code_tests::*;
use super::email_entry_tests::*;
use super::password_tests::*;
use super::postgres_tests::{count, exec};
use super::session_race_tests::{make, waiting, Change};
use super::session_tests::*;
use super::*;
use crate::webauthn::{WebAuthnConfig, WebAuthnService};

const ROBIN: &str = "robin@acme.example";
const SHOP: &str = "https://acme.example";
const ADMIN: &str = "https://admin.acme.example";
const USED: &str = "auth.challenge_invalid";
const FAILED: &str = "auth.passkey_authentication_failed";
const NOT_FOUND: &str = "auth.passkey_credential_not_found";
const BACK: &str = "auth.passkey_counter_regression";
const REGISTRATION: &str = "auth.passkey_registration_failed";
const NONE: &str = "auth.2fa_not_set_up";
const PROVE: &str = "auth.mfa_required";
const PROOF: &str = "auth.sensitive_action.proof_invalid";
const STALE: &str = "authenticated_at = now() - interval '16 minutes'";

const USER_THERE: u8 = 0x01;
const VERIFIED: u8 = 0x04;
const CAN_BACK_UP: u8 = 0x08;
const BACKED_UP: u8 = 0x10;
const NEW_KEY: u8 = 0x40;

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// An authenticator that keeps one passkey.
#[derive(Clone)]
pub(super) struct Device {
    key: SigningKey,
    id: Vec<u8>,
    /// Whose it is, once the site has said.
    owner: Option<Vec<u8>>,
    counter: u32,
    flags: u8,
    cross_origin: bool,
}

impl Device {
    pub(super) fn new() -> Self {
        let random = || RawUuid::new_v4().into_bytes();
        let secret = [random(), random()].concat();
        Self {
            key: SigningKey::from_slice(&secret).unwrap(),
            id: random().to_vec(),
            owner: None,
            counter: 0,
            flags: USER_THERE | VERIFIED,
            cross_origin: false,
        }
    }

    fn client_data(&self, kind: &str, options: &Value, origin: &str) -> Vec<u8> {
        json!({
            "type": kind,
            "challenge": options["publicKey"]["challenge"],
            "origin": origin,
            "crossOrigin": self.cross_origin,
        })
        .to_string()
        .into_bytes()
    }

    fn data(&self, flags: u8) -> Vec<u8> {
        let mut data = Sha256::digest(b"acme.example").to_vec();
        data.push(flags);
        data.extend(self.counter.to_be_bytes());
        data
    }

    /// `navigator.credentials.create()` on a site.
    pub(super) fn create(
        &mut self,
        creation: &PasskeyCreation,
        origin: &str,
    ) -> RegisterPublicKeyCredential {
        let options = serde_json::to_value(&creation.options).unwrap();
        let user = options["publicKey"]["user"]["id"].as_str().unwrap();
        self.owner = Some(URL_SAFE_NO_PAD.decode(user).unwrap());

        let mut data = self.data(self.flags | NEW_KEY);
        data.extend([0; 16]);
        data.extend(u16::try_from(self.id.len()).unwrap().to_be_bytes());
        data.extend(&self.id);
        // An ES256 key in COSE.
        let point = self.key.verifying_key().to_sec1_point(false);
        data.extend([0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
        data.extend(point.x().unwrap());
        data.extend([0x22, 0x58, 0x20]);
        data.extend(point.y().unwrap());

        let mut object = vec![0xa3];
        object.extend(b"\x63fmt\x64none\x67attStmt\xa0\x68authData\x58");
        object.push(u8::try_from(data.len()).unwrap());
        object.extend(data);
        serde_json::from_value(json!({
            "id": b64(&self.id),
            "rawId": b64(&self.id),
            "type": "public-key",
            "response": {
                "attestationObject": b64(object),
                "clientDataJSON": b64(self.client_data("webauthn.create", &options, origin)),
            },
        }))
        .unwrap()
    }

    /// `navigator.credentials.get()` on a site. A counter that has started goes up.
    pub(super) fn answer(
        &mut self,
        challenge: &PasskeyChallenge,
        origin: &str,
    ) -> PublicKeyCredential {
        if self.counter > 0 {
            self.counter += 1;
        }
        let options = serde_json::to_value(&challenge.options).unwrap();
        let client_data = self.client_data("webauthn.get", &options, origin);
        let data = self.data(self.flags);
        let signed = [data.as_slice(), &Sha256::digest(&client_data)].concat();
        let signature: Signature = self.key.sign(&signed);
        serde_json::from_value(json!({
            "id": b64(&self.id),
            "rawId": b64(&self.id),
            "type": "public-key",
            "response": {
                "authenticatorData": b64(data),
                "clientDataJSON": b64(client_data),
                "signature": b64(signature.to_der()),
                "userHandle": self.owner.as_ref().map(b64),
            },
        }))
        .unwrap()
    }
}

fn at(origin: &str) -> &'static Caller {
    Box::leak(Box::new(Caller {
        origin: Some(origin.to_string()),
        ..caller()
    }))
}

pub(super) fn service() -> WebAuthnService {
    let config = WebAuthnConfig::new("acme.example", SHOP, "Acme");
    WebAuthnService::new(config.with_additional_rp_origins([ADMIN])).unwrap()
}

pub(super) fn keyed(accounts: Accounts<Acme>) -> (Accounts<Acme>, Mailbox) {
    let (accounts, mail) = whole(accounts);
    (accounts.with_passkeys(service()), mail)
}

async fn try_add(
    accounts: &Accounts<Acme>,
    device: &mut Device,
    account: Uuid,
    session: Uuid,
) -> Result<PasskeyAdded, FlowError> {
    let shop = at(SHOP);
    let creation = accounts
        .add_passkey_start(shop, account, session, None)
        .await?;
    let created = device.create(&creation, SHOP);
    let id = creation.challenge_id;
    accounts
        .add_passkey_finish(shop, account, session, id, &created, Some(" Blue key "))
        .await
}

/// Someone with a password and a passkey, a session it raised, and the passkey's row.
struct Keyholder {
    who: Person,
    device: Device,
    session: Uuid,
    passkey: Uuid,
}

async fn keyholder(
    world: &World,
    accounts: &Accounts<Acme>,
    name: &str,
    role: &str,
    device: Device,
) -> Keyholder {
    let who = member(world, name, &[role]).await;
    exec(
        world.pool(),
        "UPDATE auth.users SET factor_setup_until = now() + interval '1 hour'".into(),
    )
    .await;
    let session = world.basic(&who).await;
    let mut device = device;
    let added = try_add(accounts, &mut device, who.id, session).await;
    Keyholder {
        who,
        device,
        session,
        passkey: added.unwrap().passkey,
    }
}

impl World {
    /// A session, also where the policy asks a password for more than itself.
    async fn basic(&self, who: &Person) -> Uuid {
        let id = who.id;
        let role: String = sqlx::query_scalar("SELECT role FROM auth.acme_role WHERE user_id = $1")
            .bind(id.into_inner())
            .fetch_one(self.pool())
            .await
            .unwrap();
        if role == "staff" || role.starts_with("Always") {
            // It lets nobody in before the first factor, so they come in as a member.
            let set = |role: &str| {
                format!("UPDATE auth.acme_role SET role = '{role}' WHERE user_id = '{id}'")
            };
            exec(self.pool(), set("member")).await;
            let session = self.sign_in(who).await.session;
            exec(self.pool(), set(&role)).await;
            session
        } else {
            self.sign_in(who).await.session
        }
    }
}

async fn enter(
    accounts: &Accounts<Acme>,
    device: &mut Device,
    address: Option<&str>,
) -> Result<SignedIn, FlowError> {
    let shop = at(SHOP);
    let challenge = accounts.passkey_start(shop, address).await?;
    let answer = device.answer(&challenge, SHOP);
    accounts
        .passkey_finish(shop, challenge.challenge_id, &answer)
        .await
}

fn ids(challenge: &PasskeyChallenge) -> Vec<Vec<u8>> {
    let allowed = &challenge.options.public_key.allow_credentials;
    assert!(allowed.iter().all(|one| one.transports.is_none()));
    allowed.iter().map(|one| one.id.clone()).collect()
}

fn remove(account: Uuid, session: Uuid, target: &str) -> Action<'_> {
    Action {
        account,
        session,
        purpose: &Purpose::PasskeyRemove,
        target: Some(target),
    }
}

async fn prove(
    accounts: &Accounts<Acme>,
    device: &mut Device,
    action: &Action<'_>,
) -> Result<ActionProof, FlowError> {
    let shop = at(SHOP);
    let challenge = accounts.prove_by_passkey_start(shop, action).await?;
    let answer = device.answer(&challenge, SHOP);
    accounts
        .prove_by_passkey_finish(shop, action, challenge.challenge_id, &answer)
        .await
}

async fn raise(
    accounts: &Accounts<Acme>,
    device: &mut Device,
    account: Uuid,
    session: Uuid,
) -> Result<RenewedSession, FlowError> {
    let shop = at(SHOP);
    let challenge = accounts
        .raise_by_passkey_start(shop, account, session)
        .await?;
    let answer = device.answer(&challenge, SHOP);
    accounts
        .raise_by_passkey_finish(shop, account, session, challenge.challenge_id, &answer)
        .await
}

fn unavailable<T>(result: Result<T, FlowError>) -> String {
    match result {
        Err(FlowError::Unavailable(error)) => format!("{error:?}"),
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("it went ahead"),
    }
}

async fn passkeys(world: &World) -> i64 {
    count(world.pool(), "auth.credential WHERE type = 'passkey'").await
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_passkey_is_added_and_signs_in() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = keyed(world.accounts.clone());
    let robin = member(&world, "robin", &["officer"]).await;
    let session = world.sign_in(&robin).await.session;
    let shop = at(SHOP);
    let start = |session| accounts.add_passkey_start(shop, robin.id, session, None);
    assert_eq!(
        code(&start(session).await),
        "auth.mfa_enrolment_closed",
        "the window"
    );
    let window = "UPDATE auth.users SET factor_setup_until = now() + interval '1 hour'";
    exec(pool, window.into()).await;

    let creation = start(session).await.unwrap();
    let selection = |creation: &PasskeyCreation| {
        let options = serde_json::to_value(&creation.options).unwrap();
        let selection = &options["publicKey"]["authenticatorSelection"];
        assert_eq!(selection["userVerification"], "required");
        (
            selection["residentKey"].clone(),
            selection["requireResidentKey"].clone(),
        )
    };
    assert_eq!(selection(&creation), (json!("preferred"), json!(false)));
    let minutes = (creation.expires_at - chrono::Utc::now()).num_minutes();
    assert!((14..=15).contains(&minutes), "{minutes}");

    // Starting may be longer ago than a fresh sign-in is by the time it finishes.
    world.set(session, STALE).await;
    let mut device = Device::new();
    let created = device.create(&creation, SHOP);
    let id = creation.challenge_id;
    let finish = |name| {
        let (accounts, created) = (accounts.clone(), created.clone());
        async move {
            accounts
                .add_passkey_finish(shop, robin.id, session, id, &created, name)
                .await
        }
    };
    let long = "n".repeat(101);
    assert_eq!(code(&finish(Some(&long)).await), "auth.bad_request");
    let added = finish(Some(" Blue key ")).await.unwrap();
    accounts.finish_sending().await;
    assert!(matches!(added.added, FactorAdded::Raised(_)));
    assert_eq!(world.area(robin.id, session).await, "ok");
    assert_eq!(mail.added(ROBIN).await, [Method::Passkey]);
    assert!(world.acme.heard.lock().unwrap().iter().any(|heard| heard
        == &format!(
            "changed {} MethodAdded(Passkey) {}",
            robin.id, shop.request_id
        )));
    let row = format!(
        "auth.credential WHERE id = '{}' AND display_name = 'Blue key'",
        added.passkey
    );
    assert_eq!(count(pool, &row).await, 1);
    let open = "auth.users WHERE factor_setup_until > clock_timestamp()";
    assert_eq!(count(pool, open).await, 0);
    assert_eq!(code(&finish(None).await), USED);

    // With the address, and with only what the picker knows.
    let by_address = accounts
        .passkey_start(shop, Some(" ROBIN@acme.example"))
        .await;
    let by_address = by_address.unwrap();
    assert_eq!(ids(&by_address), [device.id.clone()]);
    assert!(by_address.options.mediation.is_none());
    let by_picker = accounts.passkey_start(shop, None).await.unwrap();
    assert!(ids(&by_picker).is_empty());
    assert!(by_picker.options.mediation.is_some());
    for challenge in [by_address, by_picker] {
        let answer = device.answer(&challenge, SHOP);
        let id = challenge.challenge_id;
        let signed_in = accounts.passkey_finish(shop, id, &answer).await.unwrap();
        assert_eq!(signed_in.account, robin.id);
        assert_eq!(signed_in.methods, [Method::Passkey]);
        assert_eq!(world.area(robin.id, signed_in.session).await, "ok");
        let again = accounts.passkey_finish(shop, id, &answer).await;
        assert_eq!(code(&again), USED);
    }

    // Asking for one the picker can find changes nothing for those already there.
    let settings = AccountSettings::new().with_discoverable_passkeys_required(true);
    let (strict, _) = keyed(world.having(settings));
    let fresh = enter(&strict, &mut device, Some(ROBIN)).await.unwrap();
    let creation = strict.add_passkey_start(shop, robin.id, fresh.session, None);
    let creation = creation.await.unwrap();
    assert_eq!(selection(&creation), (json!("required"), json!(true)));
    let options = serde_json::to_value(&creation.options).unwrap();
    let excluded = &options["publicKey"]["excludeCredentials"];
    assert_eq!(excluded[0]["id"], b64(&device.id));
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn adding_needs_what_the_contract_asks_and_only_its_starter_finishes() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = keyed(world.accounts.clone());
    let shop = at(SHOP);
    let robin = member(&world, "robin", &["learner"]).await;
    let sam = member(&world, "sam", &["learner"]).await;
    let session = world.sign_in(&robin).await.session;
    let other = world.sign_in(&robin).await.session;
    let sams = world.sign_in(&sam).await.session;
    let start = |session, proof| accounts.add_passkey_start(shop, robin.id, session, proof);
    let finish = |account, session, id, created: RegisterPublicKeyCredential| {
        let accounts = accounts.clone();
        async move {
            accounts
                .add_passkey_finish(shop, account, session, id, &created, None)
                .await
        }
    };
    let user = |set: &str| format!("UPDATE auth.users SET {set} WHERE id = '{}'", robin.id);

    exec(pool, user("email_verified_at = NULL")).await;
    assert_eq!(code(&start(session, None).await), "auth.email_not_verified");
    exec(pool, user("email_verified_at = now()")).await;
    world.set(session, STALE).await;
    assert_eq!(
        code(&start(session, None).await),
        "auth.recent_sign_in_required"
    );
    // A proof for something else, for another session, and then the right one, once.
    let mut proofs = Vec::new();
    for (session, purpose) in [
        (session, Purpose::AuthenticatorAdd),
        (other, Purpose::PasskeyAdd),
        (session, Purpose::PasskeyAdd),
    ] {
        let sent = accounts.request_code(me(), robin.id, &purpose, None).await;
        sent.unwrap();
        let action = Action {
            account: robin.id,
            session,
            purpose: &purpose,
            target: None,
        };
        let typed = mail.code(ROBIN);
        let proof = accounts.prove_by_code(me(), &action, &typed).await;
        proofs.push(proof.unwrap().id);
    }
    assert_eq!(code(&start(session, Some(proofs[0])).await), PROOF);
    assert_eq!(code(&start(session, Some(proofs[1])).await), PROOF);
    let first = start(session, Some(proofs[2])).await.unwrap();
    assert_eq!(code(&start(session, Some(proofs[2])).await), PROOF);

    // Another person, another session, both, and a sign-in. None of them uses it up.
    let created = Device::new().create(&first, SHOP);
    let id = first.challenge_id;
    for (account, session) in [(robin.id, other), (sam.id, sams), (robin.id, sams)] {
        let tried = finish(account, session, id, created.clone()).await;
        assert_eq!(code(&tried), USED);
    }
    let at_sign_in = accounts.add_passkey_at_sign_in_finish(shop, id, &created, None);
    assert_eq!(code(&at_sign_in.await), USED);
    let done = finish(robin.id, session, id, created).await.unwrap();
    // Here a passkey is not a second factor.
    assert!(matches!(done.added, FactorAdded::Kept));

    // Each of these uses it up: no verification, another site, another challenge.
    let fresh = || async { world.sign_in(&robin).await.session };
    for case in [
        "unverified",
        "signed there",
        "sent there",
        "crossed",
        "framed",
    ] {
        let session = fresh().await;
        let creation = start(session, None).await.unwrap();
        let mut device = Device::new();
        let (mut from, mut signed) = (shop, SHOP);
        let mut asked = None;
        match case {
            "unverified" => device.flags = USER_THERE,
            "signed there" => signed = ADMIN,
            "sent there" => from = at(ADMIN),
            "framed" => device.cross_origin = true,
            _ => asked = Some(start(other, None).await.unwrap()),
        }
        let created = device.create(asked.as_ref().unwrap_or(&creation), signed);
        let id = creation.challenge_id;
        let tried = accounts
            .add_passkey_finish(from, robin.id, session, id, &created, None)
            .await;
        let expected = match case {
            "unverified" | "crossed" => REGISTRATION,
            _ => USED,
        };
        assert_eq!(code(&tried), expected, "{case}");
        let good = Device::new().create(&creation, SHOP);
        let again = finish(robin.id, session, id, good).await;
        assert_eq!(code(&again), USED, "{case}");
    }

    // Replaced, too old, and the account changed since.
    for case in ["replaced", "old", "changed", "signed out", "suspended"] {
        let session = fresh().await;
        let creation = start(session, None).await.unwrap();
        let expected = match case {
            "replaced" => {
                start(session, None).await.unwrap();
                USED
            }
            "old" => {
                exec(pool, "UPDATE auth.state SET expires_at = now()".into()).await;
                USED
            }
            "changed" => {
                exec(pool, user("security_version = security_version + 1")).await;
                USED
            }
            "signed out" => {
                world.set(session, "is_active = FALSE").await;
                "auth.session_revoked"
            }
            _ => {
                exec(pool, user("status = 'suspended'")).await;
                "auth.account_suspended"
            }
        };
        let created = Device::new().create(&creation, SHOP);
        let tried = finish(robin.id, session, creation.challenge_id, created).await;
        assert_eq!(code(&tried), expected, "{case}");
    }
    assert_eq!(passkeys(&world).await, 1);
    accounts.finish_sending().await;
    assert_eq!(mail.added(ROBIN).await, [Method::Passkey]);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_weaker_session_does_not_add_a_passkey_beside_a_second_factor() {
    let world = World::new().await;
    let (accounts, _) = keyed(world.accounts.clone());
    let robin = member(&world, "robin", &["ForAreas/Never"]).await;
    let shop = at(SHOP);
    let basic = world.sign_in(&robin).await.session;
    let creation = accounts.add_passkey_start(shop, robin.id, basic, None);
    let creation = creation.await.unwrap();
    // The owner adds an authenticator while a thief's passkey waits.
    Phone::add(&world, robin.id).await;
    let created = Device::new().create(&creation, SHOP);
    let id = creation.challenge_id;
    let added = accounts.add_passkey_finish(shop, robin.id, basic, id, &created, None);
    assert_eq!(code(&added.await), PROVE);
    let start = accounts.add_passkey_start(shop, robin.id, basic, None);
    assert_eq!(code(&start.await), PROVE);
    let raised = world.sign_in_two(&robin).await.session;
    let added = try_add(&accounts, &mut Device::new(), robin.id, raised).await;
    assert_eq!(code(&added), "ok");

    // A policy without passkeys takes none.
    let sam = member(&world, "sam", &["keyless"]).await;
    let session = world.sign_in(&sam).await.session;
    let added = try_add(&accounts, &mut Device::new(), sam.id, session).await;
    assert_eq!(code(&added), "auth.forbidden");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_passkey_is_on_one_account_also_when_two_ask_at_once() {
    let world = World::new().await;
    let (accounts, mail) = keyed(world.accounts.clone());
    let shop = at(SHOP);
    let robin = member(&world, "robin", &["member"]).await;
    let sam = member(&world, "sam", &["member"]).await;
    let people = [
        (robin.id, world.sign_in(&robin).await.session),
        (sam.id, world.sign_in(&sam).await.session),
    ];
    let mut device = Device::new();
    let mut waiting = Vec::new();
    for (account, session) in people {
        let creation = accounts.add_passkey_start(shop, account, session, None);
        let creation = creation.await.unwrap();
        let created = device.create(&creation, SHOP);
        waiting.push((account, session, creation.challenge_id, created));
    }
    let finish = |n: usize| {
        let (accounts, (account, session, id, created)) = (accounts.clone(), waiting[n].clone());
        async move {
            accounts
                .add_passkey_finish(shop, account, session, id, &created, None)
                .await
        }
    };
    let (a, b) = tokio::join!(finish(0), finish(1));
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, [REGISTRATION, "ok"]);
    assert_eq!(passkeys(&world).await, 1);

    // And later, by the same person or the other.
    for (account, session) in people {
        let tried = try_add(&accounts, &mut device, account, session).await;
        assert_ne!(code(&tried), "ok");
    }
    accounts.finish_sending().await;
    let told = mail.added(ROBIN).await.len() + mail.added("sam@acme.example").await.len();
    assert_eq!((passkeys(&world).await, told), (1, 1));
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_first_passkey_finishes_a_sign_in() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = keyed(world.accounts.clone());
    let robin = member(&world, "robin", &["staff"]).await;
    let window = "UPDATE auth.users SET factor_setup_until = now() + interval '1 hour'";
    exec(pool, window.into()).await;
    let pending = accounts
        .password_sign_in(me(), ROBIN, PASSWORD, false)
        .await;
    let typed = mail.code(ROBIN);
    let waits = accounts
        .second_factor(me(), challenge(pending), &typed)
        .await;
    let Ok(SignIn::NeedsFactorSetup(waits)) = waits else {
        panic!("{waits:?}");
    };
    let setup = waits.setup_state_id;
    let shop = at(SHOP);
    let start = |from| accounts.add_passkey_at_sign_in_start(from, setup);
    let finish = |id, created: RegisterPublicKeyCredential| {
        let accounts = accounts.clone();
        async move {
            accounts
                .add_passkey_at_sign_in_finish(shop, id, &created, None)
                .await
        }
    };
    assert_eq!(code(&start(me()).await), "auth.forbidden");
    let stranger = Box::leak(Box::new(Caller {
        origin: shop.origin.clone(),
        ..stranger(1).clone()
    }));
    assert_eq!(code(&start(stranger).await), USED);

    // A passkey that does not check out uses up its challenge, not the sign-in.
    let first = start(shop).await.unwrap();
    let mut device = Device::new();
    device.flags = USER_THERE;
    let created = device.create(&first, SHOP);
    assert_eq!(
        code(&finish(first.challenge_id, created).await),
        REGISTRATION
    );
    let second = start(shop).await.unwrap();
    assert_eq!(first.expires_at, second.expires_at);
    let mut device = Device::new();
    let created = device.create(&second, SHOP);
    let id = second.challenge_id;
    let elsewhere = accounts.add_passkey_at_sign_in_finish(stranger, id, &created, None);
    assert_eq!(code(&elsewhere.await), USED);

    exec(pool, window.replace("+ interval '1 hour'", "")).await;
    let closed = finish(id, created).await;
    assert_eq!(code(&closed), "auth.mfa_enrolment_closed");
    exec(pool, window.into()).await;
    let third = start(shop).await.unwrap();
    let created = device.create(&third, SHOP);
    let (a, b) = tokio::join!(
        finish(third.challenge_id, created.clone()),
        finish(third.challenge_id, created)
    );
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, [USED, "ok"]);
    let added = [a, b].into_iter().find_map(Result::ok).unwrap().added;
    let FactorAdded::SignedIn(signed_in) = added else {
        panic!("{added:?}");
    };
    assert_eq!(signed_in.methods, [Method::Passkey]);
    assert_eq!(world.live(robin.id).await, [signed_in.session]);
    accounts.finish_sending().await;
    assert_eq!(mail.added(ROBIN).await, [Method::Passkey]);
    assert_eq!(code(&start(shop).await), USED);
    assert_eq!(code(&enter(&accounts, &mut device, None).await), "ok");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn every_failure_before_a_signature_looks_the_same_and_is_as_much_work() {
    let world = World::new().await;
    let (accounts, _) = keyed(world.accounts.clone());
    let robin = keyholder(&world, &accounts, "robin", "member", Device::new()).await;
    let sam = keyholder(&world, &accounts, "sam", "member", Device::new()).await;
    let mut synced = Device::new();
    synced.flags |= CAN_BACK_UP | BACKED_UP;
    let kim = keyholder(&world, &accounts, "kim", "member", synced).await;
    let before = world.live(robin.who.id).await;
    let shop = at(SHOP);

    // With one subscriber alive, tracing asks only the thread that reaches a log
    // call first, and another test's thread would switch it off for good.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let logged = Logged::default();
    let writer = logged.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let listening = tracing::subscriber::set_default(subscriber);
    // Whether the signature itself was checked. The rest is wrong in what was signed, which
    // whoever sent it knows.
    for (case, reaches) in [
        ("a decoy", true),
        ("an unknown ID", true),
        ("an unknown ID, no address", true),
        ("a bad signature", true),
        ("a bad signature, no address", true),
        ("someone else's passkey", true),
        ("someone else's name on it", true),
        ("no name on it, no address", true),
        ("not backed up any more", true),
        ("an unknown ID that is backed up", true),
        ("not verified", false),
        ("not verified, unknown", false),
        ("another challenge", false),
        ("a site not on the list", false),
        ("signed on another site", false),
        ("sent from another site", false),
        ("sent from nowhere", false),
        ("in a frame", false),
    ] {
        next_hour(&world).await;
        let address = match case {
            "a decoy" => Some("nobody@acme.example"),
            "not backed up any more" => Some("kim@acme.example"),
            case if case.ends_with("no address") => None,
            _ => Some(ROBIN),
        };
        let challenge = accounts.passkey_start(shop, address).await.unwrap();
        let mut device = robin.device.clone();
        let (mut from, mut signed) = (shop, SHOP);
        let mut asked = None;
        match case {
            "a decoy" => device.id = ids(&challenge)[0].clone(),
            "an unknown ID" | "an unknown ID, no address" => device.id = vec![9; 16],
            "a bad signature" | "a bad signature, no address" => device.key = Device::new().key,
            "someone else's passkey" => device = sam.device.clone(),
            "someone else's name on it" => device.owner.clone_from(&sam.device.owner),
            "no name on it, no address" => device.owner = None,
            "not backed up any more" => {
                device = kim.device.clone();
                device.flags = USER_THERE | VERIFIED;
            }
            "an unknown ID that is backed up" => {
                device = Device::new();
                device.flags |= CAN_BACK_UP | BACKED_UP;
            }
            "not verified" => device.flags = USER_THERE,
            "not verified, unknown" => {
                device = Device::new();
                device.flags = USER_THERE;
            }
            "another challenge" => {
                asked = Some(accounts.passkey_start(shop, address).await.unwrap());
            }
            "a site not on the list" => signed = "https://acme.example.net",
            "signed on another site" => signed = ADMIN,
            "sent from another site" => from = at(ADMIN),
            "sent from nowhere" => from = me(),
            _ => device.cross_origin = true,
        }
        let answer = device.answer(asked.as_ref().unwrap_or(&challenge), signed);
        logged.0.lock().unwrap().clear();
        let id = challenge.challenge_id;
        let tried = accounts.passkey_finish(from, id, &answer).await;
        let Err(FlowError::Refused(refusal)) = &tried else {
            panic!("{case}: {tried:?}");
        };
        assert_eq!((refusal.code, refusal.http_status), (FAILED, 400), "{case}");
        let said = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
        if reaches {
            assert!(said.contains("AuthenticationFailure"), "{case}: {said}");
        }
        let good = robin.device.clone().answer(&challenge, SHOP);
        let again = accounts.passkey_finish(shop, id, &good).await;
        assert_eq!(code(&again), USED, "{case}");
    }
    drop(listening);
    assert_eq!(world.live(robin.who.id).await, before);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_decoy_is_the_same_each_time_and_needs_the_key() {
    let world = World::new().await;
    let (accounts, _) = keyed(world.accounts.clone());
    let robin = keyholder(&world, &accounts, "robin", "member", Device::new()).await;
    member(&world, "sam", &["member"]).await;
    let shop = at(SHOP);
    let ask = |accounts: &Accounts<Acme>, address: &str| {
        let (accounts, address) = (accounts.clone(), address.to_string());
        async move {
            let challenge = accounts.passkey_start(shop, Some(&address)).await;
            let challenge = challenge.unwrap();
            let mut shape = serde_json::to_value(&challenge.options).unwrap();
            shape["publicKey"]["challenge"] = Value::Null;
            shape["publicKey"]["allowCredentials"][0]["id"] = Value::Null;
            (ids(&challenge), shape.to_string())
        }
    };
    let (nobody, shape) = ask(&accounts, "nobody@acme.example").await;
    assert_eq!(nobody.len(), 1);
    let (again, _) = ask(&accounts, " Nobody@Acme.example ").await;
    assert_eq!(again, nobody);
    // An account without a passkey, a real one, and one that is suspended, look alike.
    let (sams, same) = ask(&accounts, "sam@acme.example").await;
    assert_ne!(sams, nobody);
    assert_eq!(same, shape);
    exec(
        world.pool(),
        "UPDATE auth.users SET status = 'suspended'".into(),
    )
    .await;
    let (real, same) = ask(&accounts, ROBIN).await;
    assert_eq!((real, same), (vec![robin.device.id.clone()], shape.clone()));
    for odd in ["", "a\0b@acme.example", &"x".repeat(5000)] {
        assert_eq!(ask(&accounts, odd).await.1, shape);
    }
    let mut lengths = std::collections::HashSet::new();
    for n in 0..30 {
        lengths.insert(ask(&accounts, &format!("p{n}@acme.example")).await.0[0].len());
    }
    assert_eq!(lengths, [16, 20, 32].into());

    // Another key makes others. No key, or no passkey settings, is a clear failure.
    let other = Accounts {
        codes: Some(std::sync::Arc::new(
            super::codes::CodeParts::new(
                std::sync::Arc::new(Mailbox::new(world.pool().clone())),
                super::limits::Limits {
                    secret: HmacSecret::new([8; 32]),
                    counters: crate::ratelimit::PostgresBackend::new(world.pool().clone()),
                },
                hasher(),
            )
            .unwrap(),
        )),
        ..accounts.clone()
    };
    assert_ne!(ask(&other, "nobody@acme.example").await.0, nobody);
    let keyless = world.accounts.clone().with_passkeys(service());
    for address in [Some(ROBIN), None] {
        let said = unavailable(keyless.passkey_start(shop, address).await);
        assert!(said.contains("with_mailer"), "{said}");
    }
    let said = unavailable(world.accounts.passkey_start(shop, None).await);
    assert!(said.contains("with_passkeys"), "{said}");
    // The rest say so at the start too, and not once the person has touched their key.
    let session = robin.session;
    let action = remove(robin.who.id, session, "x");
    let said = [
        unavailable(
            keyless
                .add_passkey_start(shop, robin.who.id, session, None)
                .await,
        ),
        unavailable(keyless.prove_by_passkey_start(shop, &action).await),
        unavailable(
            keyless
                .raise_by_passkey_start(shop, robin.who.id, session)
                .await,
        ),
    ];
    assert!(
        said.iter().all(|said| said.contains("with_mailer")),
        "{said:?}"
    );

    // Only from the sites on the list, and only so often from one place.
    for origin in ["https://acme.example.net", "http://acme.example", "null"] {
        let start = accounts.passkey_start(at(origin), None).await;
        assert_eq!(code(&start), "auth.forbidden", "{origin}");
    }
    assert_eq!(
        code(&accounts.passkey_start(me(), None).await),
        "auth.forbidden"
    );
    next_hour(&world).await;
    let codes = CodeSettings {
        guesses_per_ip: 2,
        ..CodeSettings::default()
    };
    let (few, _) = keyed(world.having(AccountSettings::new().with_codes(codes)));
    for expected in ["ok", "ok", "auth.rate_limited"] {
        assert_eq!(code(&few.passkey_start(shop, None).await), expected);
    }
    // It leaves the tries at a password alone.
    let password = few.password_sign_in(me(), ROBIN, "wrong", false).await;
    assert_eq!(code(&password), "auth.wrong_credentials");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn one_passkey_works_on_two_sites_but_a_ceremony_stays_on_one() {
    let world = World::new().await;
    let (accounts, _) = keyed(world.accounts.clone());
    let robin = keyholder(&world, &accounts, "robin", "member", Device::new()).await;
    let (account, session) = (robin.who.id, robin.session);
    let mut device = robin.device;
    for site in [SHOP, ADMIN] {
        let challenge = accounts.passkey_start(at(site), None).await.unwrap();
        let answer = device.answer(&challenge, site);
        let id = challenge.challenge_id;
        let signed_in = accounts.passkey_finish(at(site), id, &answer).await;
        assert_eq!(code(&signed_in), "ok", "{site}");
    }
    let target = robin.passkey.to_string();
    let action = remove(account, session, &target);
    // Started, signed and sent: at least one of the last two is another site.
    for (started, signed, sent) in [
        (SHOP, ADMIN, ADMIN),
        (ADMIN, SHOP, SHOP),
        (SHOP, ADMIN, SHOP),
        (ADMIN, SHOP, ADMIN),
        (SHOP, SHOP, ADMIN),
        (ADMIN, ADMIN, SHOP),
    ] {
        let case = format!("{started} {signed} {sent}");
        let (from, to) = (at(started), at(sent));
        for again in [false, true] {
            // Used up, so the right site does not get it either.
            let expected = if again { USED } else { FAILED };
            let challenge = accounts.passkey_start(from, None).await.unwrap();
            let id = challenge.challenge_id;
            let wrong = device.answer(&challenge, signed);
            let mut tried = accounts.passkey_finish(to, id, &wrong).await;
            if again {
                let right = device.answer(&challenge, started);
                tried = accounts.passkey_finish(from, id, &right).await;
            }
            assert_eq!(code(&tried), expected, "{case}");
        }
        let challenge = accounts.prove_by_passkey_start(from, &action).await;
        let challenge = challenge.unwrap();
        let id = challenge.challenge_id;
        let answer = device.answer(&challenge, signed);
        let proof = accounts.prove_by_passkey_finish(to, &action, id, &answer);
        assert_eq!(code(&proof.await), USED, "{case}");
        let answer = device.answer(&challenge, started);
        let proof = accounts.prove_by_passkey_finish(from, &action, id, &answer);
        assert_eq!(code(&proof.await), USED, "{case}");

        let challenge = accounts
            .raise_by_passkey_start(from, account, session)
            .await;
        let challenge = challenge.unwrap();
        let id = challenge.challenge_id;
        let answer = device.answer(&challenge, signed);
        let raised = accounts.raise_by_passkey_finish(to, account, session, id, &answer);
        assert_eq!(code(&raised.await), USED, "{case}");
        let answer = device.answer(&challenge, started);
        let raised = accounts.raise_by_passkey_finish(from, account, session, id, &answer);
        assert_eq!(code(&raised.await), USED, "{case}");
    }
    let nowhere = accounts.raise_by_passkey_start(me(), account, session);
    assert_eq!(code(&nowhere.await), "auth.forbidden");
    let nowhere = accounts.prove_by_passkey_start(me(), &action);
    assert_eq!(code(&nowhere.await), "auth.forbidden");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_change_before_or_during_a_passkey_sign_in_starts_no_session() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = keyed(world.accounts.clone());
    let shop = at(SHOP);
    for (n, change) in [
        Change::Password,
        Change::Suspended,
        Change::Roles,
        Change::PasskeyRemoved,
        Change::SignedOutEverywhere,
    ]
    .into_iter()
    .enumerate()
    {
        for (m, address) in [true, false].into_iter().enumerate() {
            next_hour(&world).await;
            let case = format!("{change:?} {address}");
            let name = format!("p{n}{m}");
            let mut who = keyholder(&world, &accounts, &name, "member", Device::new()).await;
            let account = who.who.id;
            let there = format!("{name}@acme.example");
            let address = address.then_some(there.as_str());
            let before = accounts.passkey_start(shop, address).await.unwrap();
            let during = accounts.passkey_start(shop, address).await.unwrap();
            let answer = who.device.answer(&during, SHOP);
            // The signature is right, and then it waits for the account.
            let mut tx = pool.begin().await.unwrap();
            lock_accounts(&mut tx, &[account]).await.unwrap();
            let (tried, ()) = tokio::join!(
                accounts.passkey_finish(shop, during.challenge_id, &answer),
                async {
                    waiting(pool, 1).await;
                    make(&accounts, &mut tx, account, change).await;
                    tx.commit().await.unwrap();
                }
            );
            // The version is older too, and that says nothing about the account.
            assert_eq!(code(&tried), FAILED, "{case}");
            assert!(!world.live(account).await.iter().any(|s| *s != who.session));

            // Without an address, nothing of the account was known when it started.
            let answer = who.device.answer(&before, SHOP);
            let tried = accounts
                .passkey_finish(shop, before.challenge_id, &answer)
                .await;
            let expected = match (address, change) {
                (Some(_), _) => USED,
                (None, Change::Suspended) => "auth.account_suspended",
                (None, Change::PasskeyRemoved) => FAILED,
                (None, _) => "ok",
            };
            assert_eq!(code(&tried), expected, "{case}");
        }
    }

    // A deleted account, and a policy that stopped allowing passkeys.
    let mut robin = keyholder(&world, &accounts, "robin", "member", Device::new()).await;
    let role = |role: &str| {
        let id = robin.who.id;
        format!("UPDATE auth.acme_role SET role = '{role}' WHERE user_id = '{id}'")
    };
    let (keyless, back) = (role("keyless"), role("member"));
    exec(pool, keyless).await;
    let tried = enter(&accounts, &mut robin.device, Some(ROBIN)).await;
    assert_eq!(code(&tried), FAILED);
    exec(pool, back).await;
    exec(pool, "UPDATE auth.users SET status = 'deleted'".into()).await;
    let tried = enter(&accounts, &mut robin.device, Some(ROBIN)).await;
    assert_eq!(code(&tried), "auth.account_deleted");
    // Only after a valid signature.
    robin.device.key = Device::new().key;
    let tried = enter(&accounts, &mut robin.device, Some(ROBIN)).await;
    assert_eq!(code(&tried), FAILED);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_counter_never_goes_back_and_may_stay_at_zero() {
    let world = World::new().await;
    let (accounts, _) = keyed(world.accounts.clone());
    let shop = at(SHOP);
    // Many devices never count.
    let mut zero = keyholder(&world, &accounts, "sam", "member", Device::new()).await;
    for _ in 0..2 {
        let signed_in = enter(&accounts, &mut zero.device, None).await;
        assert_eq!(code(&signed_in), "ok");
    }

    let mut counting = Device::new();
    counting.counter = 5;
    let robin = keyholder(&world, &accounts, "robin", "member", counting).await;
    let (account, session) = (robin.who.id, robin.session);
    let mut device = robin.device.clone();
    let mut copy = robin.device.clone();
    let mut stopped = robin.device.clone();
    stopped.counter = 0;
    for _ in 0..2 {
        assert_eq!(code(&enter(&accounts, &mut device, None).await), "ok");
    }
    // It now stands at 7. The copy says 6, then 7, then nothing at all.
    let sessions = world.live(account).await;
    assert_eq!(code(&enter(&accounts, &mut copy, Some(ROBIN)).await), BACK);
    assert_eq!(code(&enter(&accounts, &mut copy, None).await), BACK);
    assert_eq!(code(&enter(&accounts, &mut stopped, None).await), BACK);
    let raised = raise(&accounts, &mut stopped, account, session).await;
    assert_eq!(code(&raised), BACK);
    let target = robin.passkey.to_string();
    let action = remove(account, session, &target);
    let proof = prove(&accounts, &mut stopped, &action).await;
    assert_eq!(code(&proof), BACK);
    assert_eq!(world.live(account).await, sessions);
    // Nor does a bad signature learn that a counter went back.
    stopped.key = Device::new().key;
    assert_eq!(code(&enter(&accounts, &mut stopped, None).await), FAILED);

    // The device and its copy at once, with the same count: only one gets in.
    copy.counter = device.counter;
    let (a, b) = (
        accounts.passkey_start(shop, None).await.unwrap(),
        accounts.passkey_start(shop, None).await.unwrap(),
    );
    let (one, two) = (device.answer(&a, SHOP), copy.answer(&b, SHOP));
    let mut tx = world.pool().begin().await.unwrap();
    lock_accounts(&mut tx, &[account]).await.unwrap();
    let (a, b, ()) = tokio::join!(
        accounts.passkey_finish(shop, a.challenge_id, &one),
        accounts.passkey_finish(shop, b.challenge_id, &two),
        async {
            waiting(world.pool(), 2).await;
            tx.commit().await.unwrap();
        }
    );
    let mut said = [code(&a), code(&b)];
    said.sort_unstable();
    assert_eq!(said, [BACK, "ok"]);
    let stored = format!(
        "auth.credential WHERE id = '{}' AND metadata ->> 'last_counter' = '8' \
         AND secret_encrypted::jsonb ->> 'counter' = '8' AND last_used_at IS NOT NULL",
        robin.passkey
    );
    assert_eq!(count(world.pool(), &stored).await, 1);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_passkey_confirms_one_action_or_raises_one_session() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = keyed(world.accounts.clone());
    let shop = at(SHOP);
    let mut robin = keyholder(&world, &accounts, "robin", "member", Device::new()).await;
    let mut sam = keyholder(&world, &accounts, "sam", "member", Device::new()).await;
    let (account, session) = (robin.who.id, robin.session);
    let other = world.sign_in(&robin.who).await;
    let device = &mut robin.device;
    let target = robin.passkey.to_string();
    let action = remove(account, session, &target);

    // A basic session is raised first. Raising opens areas there and nowhere else.
    let basic = remove(account, other.session, &target);
    assert_eq!(code(&prove(&accounts, device, &basic).await), PROVE);
    let third = world.sign_in(&robin.who).await.session;
    let raised = raise(&accounts, device, account, other.session).await;
    let raised = raised.unwrap();
    assert_ne!(raised.tokens.refresh_token, other.tokens.refresh_token);
    assert_eq!(world.area(account, other.session).await, "ok");
    assert_eq!(world.area(account, third).await, PROVE);

    // A challenge to confirm does not raise, or confirm something else, and so on.
    let challenge = || async {
        let challenge = accounts.prove_by_passkey_start(shop, &action).await;
        challenge.unwrap()
    };
    let finish = |action: Action<'static>, id, answer: PublicKeyCredential| {
        let accounts = accounts.clone();
        async move {
            accounts
                .prove_by_passkey_finish(shop, &action, id, &answer)
                .await
        }
    };
    let asked = challenge().await;
    let id = asked.challenge_id;
    let answer = device.answer(&asked, SHOP);
    let raised = accounts.raise_by_passkey_finish(shop, account, session, id, &answer);
    assert_eq!(code(&raised.await), USED);
    let signed_in = accounts.passkey_finish(shop, id, &answer).await;
    assert_eq!(code(&signed_in), USED);
    let elsewhere = Action {
        session: other.session,
        ..action
    };
    let proof = accounts.prove_by_passkey_finish(shop, &elsewhere, id, &answer);
    assert_eq!(code(&proof.await), USED);
    let product = Purpose::Product(ProductPurpose::new("product.close_shop").unwrap());
    let product: &'static Purpose = Box::leak(Box::new(product));
    let another = Action {
        account,
        session,
        purpose: product,
        target: None,
    };
    assert_eq!(code(&finish(another, id, answer).await), USED);
    // That one was in the right session, so it used the challenge up.
    let answer = device.answer(&asked, SHOP);
    let proof = accounts.prove_by_passkey_finish(shop, &action, id, &answer);
    assert_eq!(code(&proof.await), USED);
    let asked = accounts
        .raise_by_passkey_start(shop, account, session)
        .await;
    let asked = asked.unwrap();
    let id = asked.challenge_id;
    let answer = device.answer(&asked, SHOP);
    let proof = accounts.prove_by_passkey_finish(shop, &action, id, &answer);
    assert_eq!(code(&proof.await), USED);

    // Someone else's passkey, an unknown one, a bad signature, and no verification.
    let mut wrong = device.clone();
    wrong.key = Device::new().key;
    let mut unverified = device.clone();
    unverified.flags = USER_THERE;
    for (mut device, expected) in [
        (sam.device.clone(), NOT_FOUND),
        (Device::new(), NOT_FOUND),
        (wrong, FAILED),
        (unverified, FAILED),
    ] {
        let proof = prove(&accounts, &mut device, &action).await;
        assert_eq!(code(&proof), expected);
        let raised = raise(&accounts, &mut device, account, session).await;
        assert_eq!(code(&raised), expected);
    }

    // The proof works for what it names, once, and not to raise. The account changed, the
    // passkey went, and the challenge was replaced or too old: nothing.
    let proof = prove(&accounts, device, &action).await.unwrap().id;
    let mut tx = pool.begin().await.unwrap();
    let wrong = accounts.claim_proof(&mut tx, &basic, proof).await;
    assert_eq!(code(&wrong), PROOF);
    drop(tx);
    let mut tx = pool.begin().await.unwrap();
    let method = accounts.claim_proof(&mut tx, &action, proof).await;
    assert_eq!(method.unwrap(), Method::Passkey);
    tx.commit().await.unwrap();
    for change in ["replaced", "old", "changed", "removed", "signed out"] {
        let there = "UPDATE auth.credential SET verified = TRUE";
        exec(pool, there.into()).await;
        let asked = challenge().await;
        let answer = device.answer(&asked, SHOP);
        let expected = match change {
            "replaced" => {
                challenge().await;
                USED
            }
            "old" => {
                exec(pool, "UPDATE auth.state SET expires_at = now()".into()).await;
                USED
            }
            "changed" => {
                let sql = "UPDATE auth.users SET security_version = security_version + 1";
                exec(pool, sql.into()).await;
                USED
            }
            "removed" => {
                let sql = "UPDATE auth.credential SET verified = FALSE WHERE id = ";
                exec(pool, format!("{sql}'{target}'")).await;
                NOT_FOUND
            }
            _ => {
                world.set(session, "is_active = FALSE").await;
                "auth.session_revoked"
            }
        };
        let id = asked.challenge_id;
        let proof = accounts.prove_by_passkey_finish(shop, &action, id, &answer);
        assert_eq!(code(&proof.await), expected, "{change}");
    }

    // None on the account, or one that is no second factor there.
    let pat = member(&world, "pat", &["member"]).await;
    let pats = world.sign_in(&pat).await.session;
    let raised = raise(&accounts, &mut sam.device, pat.id, pats).await;
    assert_eq!(code(&raised), NONE);
    let another = Action {
        account: pat.id,
        session: pats,
        ..another
    };
    let proof = prove(&accounts, &mut sam.device, &another).await;
    assert_eq!(code(&proof), NONE);
    let mut lee = keyholder(&world, &accounts, "lee", "learner", Device::new()).await;
    let raised = raise(&accounts, &mut lee.device, lee.who.id, lee.session).await;
    assert_eq!(code(&raised), NONE);
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn renaming_and_removing_look_up_account_and_passkey_together() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = keyed(world.accounts.clone());
    let mut robin = keyholder(&world, &accounts, "robin", "member", Device::new()).await;
    let sam = keyholder(&world, &accounts, "sam", "member", Device::new()).await;
    let (account, session) = (robin.who.id, robin.session);
    let shop = at(SHOP);

    let rename = |passkey, name| accounts.rename_passkey(account, session, passkey, name);
    assert_eq!(code(&rename(sam.passkey, Some("Mine")).await), NOT_FOUND);
    assert_eq!(code(&rename(Uuid::new_v7(), Some("Mine")).await), NOT_FOUND);
    assert_eq!(
        code(&rename(robin.passkey, Some("a\nb")).await),
        "auth.bad_request"
    );
    let named = |name: &str| format!("auth.credential WHERE display_name = '{name}'");
    assert_eq!(count(pool, &named("Blue key")).await, 2);
    let longest = "é".repeat(100);
    rename(robin.passkey, Some(&longest)).await.unwrap();
    assert_eq!(count(pool, &named(&longest)).await, 1);
    rename(robin.passkey, Some("  ")).await.unwrap();
    let nameless = "auth.credential WHERE type = 'passkey' AND display_name IS NULL";
    assert_eq!(count(pool, nameless).await, 1);

    // Someone else's gets the reply one that is not there gets, and the proof still works.
    let target = robin.passkey.to_string();
    let action = remove(account, session, &target);
    let proof = prove(&accounts, &mut robin.device, &action).await;
    let proof = proof.unwrap().id;
    let gone = |passkey, proof| accounts.remove_passkey(shop, account, session, passkey, proof);
    for passkey in [sam.passkey, Uuid::new_v7()] {
        assert_eq!(code(&gone(passkey, proof).await), "ok");
    }
    assert_eq!(passkeys(&world).await, 2);
    assert_eq!(code(&gone(robin.passkey, Uuid::new_v7()).await), PROOF);
    // A proof names one passkey.
    let mut second = Device::new();
    let other = try_add(&accounts, &mut second, account, session).await;
    let other = other.unwrap().passkey;
    assert_eq!(code(&gone(other, proof).await), PROOF);

    // The product's step fails, and everything stays. Then two requests remove it.
    *world.acme.broken.lock().unwrap() = true;
    unavailable(gone(robin.passkey, proof).await);
    *world.acme.broken.lock().unwrap() = false;
    let (a, b) = tokio::join!(gone(robin.passkey, proof), gone(robin.passkey, proof));
    assert_eq!([code(&a), code(&b)], ["ok"; 2]);
    accounts.finish_sending().await;
    assert_eq!(mail.warned(ROBIN).await, ["removed Passkey"]);
    let removed = "auth.acme_audit WHERE what LIKE '%MethodRemoved(Passkey)%'";
    assert_eq!(count(pool, removed).await, 1);
    // Kept as evidence, once, where nothing can sign in with it.
    let kept = format!(
        "auth.removed_credential WHERE credential_id = '{target}' AND type = 'passkey' \
         AND reason = 'removed'"
    );
    assert_eq!(count(pool, &kept).await, 1);
    let tried = enter(&accounts, &mut robin.device, None).await;
    assert_eq!(code(&tried), FAILED);
    assert_eq!(code(&enter(&accounts, &mut second, None).await), "ok");
    // It can go on another account at once.
    let moved = try_add(&accounts, &mut robin.device, sam.who.id, sam.session).await;
    assert_eq!(code(&moved), "ok");
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn removing_never_leaves_someone_without_what_the_policy_needs() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, mail) = keyed(world.accounts.clone());
    let shop = at(SHOP);
    let last = "auth.last_mfa_factor";
    let way_in = "auth.sign_in_method.last_method";
    let enrol = "auth.mfa_enrolment_required";
    // What else is on the account, whether it may go, and what this session and the other
    // one open afterwards.
    for (n, (role, phone, password, expected, areas)) in [
        ("officer", false, true, last, None),
        ("officer", true, true, "ok", Some(("ok", PROVE))),
        ("staff", false, true, last, None),
        ("staff", true, true, "ok", Some(("ok", PROVE))),
        ("Always/Always", false, true, "ok", Some((enrol, enrol))),
        ("Always/Always", false, false, last, None),
        ("ForAreas/Never", false, true, "ok", Some((enrol, enrol))),
        // Not a second factor, so both sessions stay as they were.
        ("learner", false, true, "ok", None),
        ("no entry", false, false, way_in, None),
    ]
    .into_iter()
    .enumerate()
    {
        next_hour(&world).await;
        let case = format!("{role} {phone} {password}");
        let name = format!("p{n}");
        let address = format!("{name}@acme.example");
        let mut who = keyholder(&world, &accounts, &name, role, Device::new()).await;
        let (account, here) = (who.who.id, who.session);
        if phone {
            Phone::add(&world, account).await;
        }
        if !password {
            let sql = "DELETE FROM auth.credential WHERE type = 'password' AND user_id = ";
            exec(pool, format!("{sql}'{account}'")).await;
        }
        let there = enter(&accounts, &mut who.device, None).await.unwrap();
        let target = who.passkey.to_string();
        let action = remove(account, here, &target);
        let proof = prove(&accounts, &mut who.device, &action).await;
        let proof = proof.unwrap().id;
        let before = world.row(there.session).await;
        let version = world.version(account).await;
        let gone = accounts.remove_passkey(shop, account, here, who.passkey, proof);
        assert_eq!(code(&gone.await), expected, "{case}");
        accounts.finish_sending().await;
        let open = format!("auth.verification_session WHERE id = '{proof}' AND used_at IS NULL");
        assert_eq!(
            count(pool, &open).await,
            i64::from(expected != "ok"),
            "{case}"
        );
        if expected != "ok" {
            assert_eq!(world.version(account).await, version, "{case}");
            assert_eq!(mail.warned(&address).await, [""; 0], "{case}");
            let still = enter(&accounts, &mut who.device, None).await;
            assert_eq!(code(&still), "ok", "{case}");
            continue;
        }
        assert_eq!(world.version(account).await, version + 1, "{case}");
        assert_eq!(mail.warned(&address).await, ["removed Passkey"], "{case}");
        assert_eq!(world.live(account).await.len(), 2, "{case}");
        if let Some((here_opens, there_opens)) = areas {
            assert_eq!(world.area(account, here).await, here_opens, "{case}");
            let opens = world.area(account, there.session).await;
            assert_eq!(opens, there_opens, "{case}");
        } else {
            let after = world.row(there.session).await;
            assert_eq!(after["auth_methods"], before["auth_methods"], "{case}");
        }
    }
    world.done().await;
}

#[tokio::test]
#[ignore = "requires a Postgres test database (UNDERLAY_TEST_DATABASE_URL or Docker)"]
async fn a_passkey_signs_in_during_lockout_and_storage_failures_leave_no_session() {
    let world = World::new().await;
    let pool = world.pool();
    let (accounts, _) = keyed(world.accounts.clone());
    let mut robin = keyholder(&world, &accounts, "robin", "member", Device::new()).await;
    for _ in 0..5 {
        let tried = accounts.password_sign_in(me(), ROBIN, "wrong", false).await;
        assert_eq!(code(&tried), "auth.wrong_credentials");
    }
    let locked = accounts.password_sign_in(me(), ROBIN, PASSWORD, false);
    assert_eq!(code(&locked.await), "auth.rate_limited");
    let device = &mut robin.device;
    assert_eq!(code(&enter(&accounts, device, Some(ROBIN)).await), "ok");

    let live = world.live(robin.who.id).await;
    *world.acme.broken.lock().unwrap() = true;
    unavailable(enter(&accounts, device, None).await);
    *world.acme.broken.lock().unwrap() = false;
    assert_eq!(world.live(robin.who.id).await, live);
    // A row that cannot be read signs nobody in, and shows as any other failure.
    let sql = "UPDATE auth.credential SET secret_encrypted = 'x' WHERE type = 'passkey'";
    exec(pool, sql.into()).await;
    assert_eq!(code(&enter(&accounts, device, None).await), FAILED);
    assert_eq!(count(pool, "auth.state").await, 0);
    world.done().await;
}
