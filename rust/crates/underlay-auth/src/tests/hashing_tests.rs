use super::*;

#[test]
fn hash_is_nondeterministic_and_verifies() {
    let hasher = Argon2Hasher::new();
    let password = b"correct horse battery staple";

    let h1 = hasher.hash_password(password).unwrap();
    let h2 = hasher.hash_password(password).unwrap();

    assert_ne!(h1, h2);
    assert!(hasher.verify_password(password, &h1).unwrap());
    assert!(hasher.verify_password(password, &h2).unwrap());
    assert!(!hasher.verify_password(b"wrong", &h1).unwrap());

    // Verifying should use parameters from the PHC string, not the current hasher params.
    let weaker = Argon2Hasher::with_params(32768, 2, 2);
    assert!(weaker.verify_password(password, &h1).unwrap());
}

#[test]
fn needs_rehash_detects_algorithm_and_params() {
    let hasher = Argon2Hasher::new();
    let password = b"password";
    let hash = hasher.hash_password(password).unwrap();

    assert!(!hasher.needs_rehash(&hash));

    let mutated_alg = hash.replacen("$argon2id$", "$argon2i$", 1);
    assert!(hasher.needs_rehash(&mutated_alg));

    let weaker = Argon2Hasher::with_params(32768, 2, 4);
    assert!(weaker.needs_rehash(&hash));
}

// Generated through Argon2Hasher 0.5; these are synthetic passwords only.
#[test]
fn verifies_argon2_05_hashes_and_preserves_new_hash_parameters() {
    let fixtures: serde_json::Value =
        serde_json::from_str(include_str!("argon2_05_fixtures.json")).unwrap();
    let verifier = Argon2Hasher::new();
    for fixture in fixtures.as_array().unwrap() {
        let password = fixture["password"].as_str().unwrap();
        let hash = fixture["hash"].as_str().unwrap();
        assert!(verifier.verify_password(password.as_bytes(), hash).unwrap());
        assert!(!verifier.verify_password(b"wrong", hash).unwrap());
    }
    let hash = verifier.hash_password(b"new password").unwrap();
    assert!(hash.starts_with("$argon2id$v=19$m=65536,t=3,p=4$"));
    assert!(!verifier.needs_rehash(&hash));
}

#[cfg(feature = "accounts")]
#[test]
fn what_is_left_of_the_work_adds_up_to_all_of_it() {
    let hash = "$argon2id$v=19$m=65536,t=3,p=4$c2FsdHNhbHQ$aGFzaA";
    let all = Work::of(hash).unwrap();
    assert_eq!(all, Argon2Hasher::new().work());
    assert_eq!(Work::new(65_536, 3), all);
    assert_eq!(all.max(Work::new(65_536, 4)), Work::new(65_536, 4));
    assert_eq!(all.max(Work::new(8, 1)), all);
    assert_eq!(Work::of("changed"), None);

    let total = |parts: Vec<Work>| parts.into_iter().map(Work::total).sum::<u64>();
    for done in [0, 8, 19_456 * 2, 65_536, 65_536 * 2 + 100] {
        assert_eq!(total(all.after(done)) + done, all.total(), "{done}");
    }
    assert_eq!(all.after(all.total()), []);
    assert_eq!(all.after(u64::MAX), []);
}
