use super::{fingerprint, HmacSecret};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// RFC 4231, test case 2. Stored hashes depend on this never changing.
#[test]
fn signs_as_the_standard_says_however_the_parts_are_split() {
    let secret = HmacSecret::new("Jefe");
    let expected = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
    assert_eq!(
        hex(&secret.sign(&[b"what do ya want for nothing?"])),
        expected
    );
    assert_eq!(
        hex(&secret.sign(&[b"what do ya ", b"", b"want for nothing?"])),
        expected
    );
}

#[test]
fn verifies_when_any_tag_matches() {
    let secret = HmacSecret::new("Jefe");
    let right = secret.sign(&[b"body"]);
    let mut wrong = right;
    wrong[31] ^= 1;
    assert!(secret.verify_any(&[b"body"], &[right]));
    assert!(secret.verify_any(&[b"body"], &[wrong, right, wrong]));
    assert!(!secret.verify_any(&[b"body"], &[wrong]));
    assert!(!secret.verify_any(&[b"body"], &[]));
    assert!(!secret.verify_any(&[b"bodi"], &[right]));
}

#[test]
fn a_padded_secret_is_the_same_key_with_another_fingerprint() {
    let secret = HmacSecret::new("Jefe");
    let padded = HmacSecret::new("Jefe\0");
    assert!(secret.is_same_key(&padded));
    assert!(!secret.is_same_key(&HmacSecret::new("Jeff")));
    assert_ne!(secret.fingerprint(), padded.fingerprint());
    assert_eq!(secret.fingerprint(), fingerprint(b"Jefe"));
    assert_eq!(secret.byte_len(), 4);
    assert_eq!(format!("{secret:?}"), "HmacSecret([REDACTED])");
}
