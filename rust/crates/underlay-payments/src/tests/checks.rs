//! The signature, how often alerts go out, and the settings.

use std::time::{Duration, Instant};

use crate::alerts::RefusalWatch;
use crate::signature::signed_by;
use crate::testing::EventSigner;
use crate::{
    AccountMustBe, AccountName, AccountSettings, Attention, EventStatus, Mode, PaymentStatus,
};
use underlay_core::secret::HmacSecret;

const SECRET: &str = "scripted_signing_secret_number_one";
const OTHER: &str = "scripted_signing_secret_number_two";
const BODY: &[u8] = br#"{"id":"evt_1"}"#;
const NOW: i64 = 1_798_000_000;

fn signers(header: &str, body: &[u8]) -> Vec<usize> {
    signed_by(
        header,
        body,
        &[HmacSecret::new(SECRET), HmacSecret::new(OTHER)],
        NOW,
    )
}

#[test]
fn a_signature_is_the_one_stripe_would_make() {
    // Made with `openssl dgst -sha256 -hmac`, not with this crate.
    let header = "t=1798000000,v1=bb2f06fd796e04ac8464b70d888dafe55f198460c11dabcf421d1c6c5fdfb010";
    assert_eq!(EventSigner::new(SECRET).sign_at(BODY, NOW), header);
    assert_eq!(signers(header, BODY), [0]);
}

#[test]
fn a_right_signature_passes_for_five_minutes_either_way() {
    let sign = |time| EventSigner::new(SECRET).sign_at(BODY, time);
    for time in [NOW, NOW - 300, NOW + 300] {
        assert_eq!(signers(&sign(time), BODY), [0], "{time}");
    }
    for time in [NOW - 301, NOW + 301, 0] {
        assert!(signers(&sign(time), BODY).is_empty(), "{time}");
    }
}

#[test]
fn either_secret_may_sign_while_one_is_replaced() {
    let old = EventSigner::new(SECRET).sign_at(BODY, NOW);
    let new = EventSigner::new(OTHER).sign_at(BODY, NOW);
    let (_, new_signature) = new.split_once(',').unwrap();
    assert_eq!(signers(&new, BODY), [1]);
    assert_eq!(signers(&format!("{old},{new_signature}"), BODY), [0, 1]);
    // Any order, and entries we do not know are ignored.
    let (time, signature) = old.split_once(',').unwrap();
    let header = format!("v0=00,{signature},destination=we_1,secret={OTHER}, {time}");
    assert_eq!(signers(&header, BODY), [0]);
}

#[test]
fn wrong_missing_and_altered_signatures_are_refused() {
    let good = EventSigner::new(SECRET).sign_at(BODY, NOW);
    let (time, signature) = good.split_once(',').unwrap();
    let hex = signature.trim_start_matches("v1=");
    for header in [
        String::new(),
        "t=".into(),
        time.into(),
        signature.into(),
        format!("{time},v1="),
        format!("{time},v1={}", &hex[..62]),
        format!("{time},v1={hex}00"),
        format!("{time},v1={}zz", &hex[..62]),
        // The right hash under another scheme.
        format!("{time},v0={hex}"),
        format!("{time},v2={hex}"),
        // Another time than the one signed, and two of them.
        format!("t={},{signature}", NOW + 1),
        format!("{time},t={},{signature}", NOW + 1),
        format!("t=+{NOW},{signature}"),
        format!("t=0{NOW},{signature}"),
        format!("t=99999999999999999999,{signature}"),
        EventSigner::new("someone_elses_signing_secret_here").sign_at(BODY, NOW),
        // Far more signatures than Stripe sends.
        format!("{time}{}", format!(",v1={}", "0".repeat(64)).repeat(16)) + "," + signature,
    ] {
        assert!(signers(&header, BODY).is_empty(), "{header}");
    }
    for index in 0..BODY.len() {
        let mut altered = BODY.to_vec();
        altered[index] ^= 1;
        assert!(signers(&good, &altered).is_empty(), "byte {index}");
    }
    assert!(signers(&good, b"").is_empty());
}

#[test]
fn ten_refusals_in_ten_minutes_alert_once_an_hour() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut watch = RefusalWatch::default();
    // Nine is not enough, and neither are ten spread over longer.
    assert!((0..9).all(|n| !watch.refused(at(n * 100))));
    assert!(!watch.refused(at(900)));
    // Ten close together are.
    let raised: Vec<u64> = (1000..1100).filter(|n| watch.refused(at(*n))).collect();
    assert_eq!(raised.len(), 1);
    let first = raised[0];
    assert!(!(1100..first + 3600).any(|n| watch.refused(at(n))));
    assert!(watch.refused(at(first + 3600)));

    assert!(watch.too_large(at(0)) && !watch.too_large(at(3599)) && watch.too_large(at(3600)));
}

#[test]
fn settings_have_two_words_and_show_no_secret() {
    for must_be in [AccountMustBe::Test, AccountMustBe::Live] {
        assert_eq!(must_be.as_str().parse(), Ok(must_be));
        let json = format!("\"{}\"", must_be.as_str());
        assert_eq!(
            serde_json::from_str::<AccountMustBe>(&json).unwrap(),
            must_be
        );
    }
    for word in ["", "test", "not_checked", "MUST_BE_TEST"] {
        assert!(word.parse::<AccountMustBe>().is_err(), "{word}");
    }
    for name in ["", "Main", "main account", "a@b", &"a".repeat(65)] {
        assert!(AccountName::new(name).is_err(), "{name}");
    }
    let account = AccountSettings::new(
        AccountName::new("main").unwrap(),
        AccountMustBe::Test,
        "scripted_key_hidden",
        [SECRET],
    );
    let printed = format!("{account:?}");
    assert!(printed.contains("main") && printed.contains("Test"));
    assert!(!printed.contains("hidden") && !printed.contains("scripted"));
}

#[test]
fn stored_words_read_back_and_unknown_ones_are_not_guessed() {
    for status in PaymentStatus::ALL {
        assert_eq!(PaymentStatus::parse(status.as_str()), Some(*status));
    }
    assert_eq!(PaymentStatus::parse("Paid"), None);
    assert_eq!(EventStatus::parse("finished"), None);
    assert_eq!(Mode::parse("sandbox"), None);
    for word in [
        "unmatched",
        "lost_row",
        "amount_differs",
        "currency_differs",
        "paid_twice",
        "still_open",
        "goes_backwards",
        "credit_note",
        "refund_missing",
        "unknown_status",
        "not_told",
        "product:seat_taken",
    ] {
        assert_eq!(Attention::parse(word).unwrap().to_string(), word);
    }
    for unknown in ["", "product:", "product", "something_new"] {
        assert_eq!(Attention::parse(unknown), None, "{unknown}");
    }
}
