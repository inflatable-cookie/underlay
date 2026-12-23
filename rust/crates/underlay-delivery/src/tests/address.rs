use underlay_email::EmailAddress;

use super::canonical;
use crate::{AddressError, CanonicalAddress};

#[test]
fn spellings_of_one_address_are_equal() {
    for (one, other) in [
        ("Person@Example.COM", "person@example.com"),
        (" person@example.com ", "person@example.com"),
        ("person@bücher.example", "person@xn--bcher-kva.example"),
        ("person@BÜCHER.example", "person@XN--BCHER-KVA.example"),
        ("person@例え.テスト", "person@xn--r8jz45g.xn--zckzah"),
    ] {
        assert_eq!(canonical(one), canonical(other), "{one}");
    }
}

#[test]
fn different_addresses_stay_different() {
    for (one, other) in [
        ("person+tag@example.com", "person@example.com"),
        ("per.son@example.com", "person@example.com"),
        // Only A to Z is folded, as for accounts.
        ("É@example.com", "é@example.com"),
        ("person@bücher.example", "person@bucher.example"),
        ("person@straße.example", "person@strasse.example"),
    ] {
        assert_ne!(canonical(one), canonical(other), "{one}");
    }
}

#[test]
fn a_domain_without_an_ascii_form_is_refused_without_quoting_it() {
    for address in [
        "person@example.com.",
        "person@example..com",
        "person@xn--a.example",
        "person@[192.0.2.1]",
        "person@exa%6dple.com",
        "person@other.com>.example",
        "person@example.com\n",
        "no-at-sign",
    ] {
        // The fields are public, so a caller can skip the first check.
        let raw = EmailAddress {
            email: address.into(),
            name: None,
        };
        let error: AddressError = CanonicalAddress::new(&raw).expect_err(address);
        assert_eq!(error.to_string(), "the email address cannot be used");
    }
    let long = format!("person@{}.example", "a".repeat(64));
    assert!(CanonicalAddress::new(&EmailAddress::new(long).unwrap()).is_err());
}

#[test]
fn debug_output_hides_the_address() {
    assert_eq!(
        format!("{:?}", canonical("person@example.com")),
        "CanonicalAddress([REDACTED])"
    );
}
