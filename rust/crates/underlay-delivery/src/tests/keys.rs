use super::{canonical, held, settings};
use crate::{HashKey, HashKeys, KeyError, KeyUse};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// These bytes are stored. If this test fails, every existing stop is off.
#[test]
fn stored_hashes_never_change() {
    let hashes = held(None).address_hashes(&canonical("Receiver@example.com"));
    assert_eq!(hashes.len(), 1);
    assert_eq!(hashes[0].key_id(), "address-1");
    assert_eq!(
        hex(hashes[0].hash()),
        "df093b14dc904ed1acd2caa95870b60ac3b641f536a9b4b6cef29f5ccf18677f"
    );
    let (id, key_use, method, check) = crate::keys::stored_row(&settings()[0]);
    assert_eq!(
        (id.as_str(), key_use, method),
        ("address-1", "address", "hmac-sha-256")
    );
    assert_eq!(
        hex(&check),
        "896d969395d154f2d03c1ef0f140f2fa078afc989079f92d93c0e23d3d549fe4"
    );
}

#[test]
fn a_lookup_tries_every_address_key_and_no_other() {
    let newer = HashKey::new("address-2", KeyUse::Address, [b'b'; 32]).unwrap();
    let hashes = held(Some(newer)).address_hashes(&canonical("receiver@example.com"));
    let ids: Vec<_> = hashes.iter().map(|hash| hash.key_id()).collect();
    assert_eq!(ids, ["address-1", "address-2"]);
    assert_ne!(hashes[0].hash(), hashes[1].hash());
}

#[test]
fn bad_settings_are_refused_by_name() {
    let key = |id: &str, key_use, letter: u8| HashKey::new(id, key_use, vec![letter; 32]).unwrap();
    let with = |extra| HashKeys::new(settings().into_iter().chain([extra]).collect()).unwrap_err();

    assert_eq!(
        with(key("address-1", KeyUse::Address, b'z')),
        KeyError::RepeatedId {
            id: "address-1".into()
        }
    );
    // HMAC reads a secret and the same one with zeros after it as one key.
    let mut padded = vec![b'a'; 32];
    padded.push(0);
    assert!(matches!(
        with(HashKey::new("event-2", KeyUse::Event, padded).unwrap()),
        KeyError::SameSecret { .. }
    ));
    // Reused under another use, it would link the two.
    let reused = with(key("event-2", KeyUse::Event, b'a'));
    assert_eq!(
        reused.to_string(),
        r#"keys "address-1" and "event-2" have the same secret"#
    );
    assert_eq!(
        HashKeys::new(settings()[..2].to_vec()).unwrap_err(),
        KeyError::NoKey {
            key_use: KeyUse::Event
        }
    );

    let secret = "only-thirty-one-bytes-of-secret";
    assert_eq!(secret.len(), 31);
    let short = HashKey::new("address-2", KeyUse::Address, secret).unwrap_err();
    assert_eq!(
        short.to_string(),
        r#"the secret for key "address-2" is shorter than 32 bytes"#
    );
    for id in ["", "two words", "line\nbreak", &"x".repeat(101)] {
        assert_eq!(
            HashKey::new(id, KeyUse::Dedupe, [b'q'; 32]).unwrap_err(),
            KeyError::BadId {
                key_use: KeyUse::Dedupe
            }
        );
    }
}

#[test]
fn debug_output_holds_no_secret_or_hash() {
    let keys = held(None);
    let hash = &keys.address_hashes(&canonical("receiver@example.com"))[0];
    let printed = format!("{keys:?} {hash:?}");
    assert!(printed.contains("address-1"));
    assert!(!printed.contains("aaaa") && !printed.contains("97, 97"));
    assert!(!printed.contains("223, 9"), "{printed}");
}
