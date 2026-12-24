use chrono::{TimeZone, Utc};
use serde_json::json;
use underlay_core::Uuid;

use super::*;
use crate::session::Tokens;

#[test]
fn stored_methods_and_purposes_round_trip() {
    for (method, stored) in [
        (Method::Password, "password"),
        (Method::EmailCode, "email_totp"),
        (Method::Authenticator, "totp"),
        (Method::RecoveryCode, "recovery_code"),
        (Method::Passkey, "passkey"),
        (Method::Google, "oauth_google"),
    ] {
        assert_eq!(method.as_str(), stored);
        assert_eq!(stored.parse(), Ok(method));
        assert_eq!(serde_json::to_value(method).unwrap(), json!(stored));
    }

    for stored in [
        "entry",
        "google_confirm",
        "contact_confirm",
        "login",
        "email_verify",
        "email_new_address",
        "password_reset",
        "password_set",
        "password_change",
        "email_change",
        "passkey_add",
        "authenticator_add",
        "google_add",
        "passkey_remove",
        "authenticator_remove",
        "google_remove",
        "product.close_shop",
    ] {
        assert_eq!(stored.parse::<Purpose>().unwrap().as_str(), stored);
    }
}

#[test]
fn an_unknown_stored_word_is_refused() {
    assert!("sms".parse::<Method>().is_err());
    assert!("kiosk".parse::<DeviceKind>().is_err());
    // Not a shared purpose, and a product's own must say so.
    for purpose in [
        "sensitive_action",
        "close_shop",
        "product.",
        "product. ",
        "",
    ] {
        assert!(purpose.parse::<Purpose>().is_err(), "{purpose}");
        assert!(ProductPurpose::new(purpose).is_none(), "{purpose}");
    }
}

#[test]
fn session_proofs_use_the_stored_shape() {
    let proof = SessionProof {
        method: Method::Authenticator,
        at: Utc.with_ymd_and_hms(2026, 12, 23, 9, 0, 0).unwrap(),
    };
    let stored = json!({"method": "totp", "at": "2026-12-23T09:00:00Z"});
    assert_eq!(serde_json::to_value(&proof).unwrap(), stored);
    assert_eq!(
        serde_json::from_value::<SessionProof>(stored).unwrap(),
        proof
    );
}

#[test]
fn the_default_policy_is_the_strict_one() {
    let policy = SignInPolicy::default();
    assert!(policy.password && policy.passkey);
    assert!(!policy.email_entry && !policy.google && !policy.change_own_email);
    assert_eq!(policy.second_factor, SecondFactor::Always);
    assert_eq!(policy.factor_setup, FactorSetup::WhileOpen);
    assert_eq!(policy.email_as_second_factor, EmailFactor::Never);
    assert_eq!(policy.session_limit.map(|limit| limit.get()), Some(2));
}

#[test]
fn printing_a_sign_in_hides_its_tokens() {
    let signed_in = SignedIn {
        account: Uuid::new_v7(),
        email: AccountEmail {
            address: "robin@acme.example".to_string(),
            verified: true,
        },
        session: Uuid::new_v7(),
        tokens: Tokens {
            access_token: "access-value".to_string(),
            refresh_token: "refresh-value".to_string(),
        },
        access_token_expires_at: Utc::now(),
        refresh_token_expires_at: Utc::now(),
        roles: vec!["learner".to_string()],
        device: DeviceKind::Personal,
        second_factor: SecondFactorState {
            enrolled: false,
            proved_at: None,
            raised_until: None,
        },
        methods: vec![Method::EmailCode],
        auth_outcome: AuthOutcome::Signup,
        email_code: Some(Uuid::new_v7()),
        first_proof: None,
    };
    let printed = format!("{:?}", SignIn::Done(signed_in));
    assert!(!printed.contains("access-value") && !printed.contains("refresh-value"));
    assert!(!printed.contains("acme.example"), "{printed}");
}
