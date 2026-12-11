use std::sync::Arc;

use crate::AuthError;

use super::super::{PasswordAuthError, PasswordConfig};
use super::support::{make_user, service, MemoryRepo};

#[tokio::test]
async fn failed_logins_look_identical_for_real_and_unknown_emails_through_lockout() {
    // Default config: lockout after 5 failures. Six wrong passwords cross the
    // lockout threshold and stay past it; neither kind of email may reveal
    // itself through error codes or retry-after values.
    let user = make_user("oracle@example.com");
    let repo = Arc::new(MemoryRepo::new(10));
    repo.insert_user(user.clone()).await;
    let service = service(repo, None);
    service
        .set_password(user.id, "S0mething$trong!")
        .await
        .unwrap();

    let mut real = Vec::new();
    let mut unknown = Vec::new();
    for _ in 0..6 {
        real.push(
            service
                .verify_login(&user.email, "wrong")
                .await
                .unwrap_err(),
        );
        unknown.push(
            service
                .verify_login("nobody@example.com", "wrong")
                .await
                .unwrap_err(),
        );
    }

    let real_codes: Vec<AuthError> = real.iter().cloned().map(AuthError::from).collect();
    let unknown_codes: Vec<AuthError> = unknown.iter().cloned().map(AuthError::from).collect();
    assert_eq!(real_codes, unknown_codes);
    assert!(
        real_codes
            .iter()
            .all(|code| code == &AuthError::WrongCredentials),
        "every wrong-password failure must be WrongCredentials, got {real_codes:?}"
    );
    assert!(real
        .iter()
        .chain(unknown.iter())
        .all(|err| !matches!(err, PasswordAuthError::AccountLocked { .. })));

    // Lockout still blocks sign-in, and only a correct password reveals it.
    let err = service
        .verify_login(&user.email, "S0mething$trong!")
        .await
        .unwrap_err();
    match err {
        PasswordAuthError::AccountLocked {
            retry_after_seconds,
        } => assert!((1..=900).contains(&retry_after_seconds)),
        other => panic!("correct password during lockout must be AccountLocked, got {other:?}"),
    }
}

#[tokio::test]
async fn lockout_triggers_after_n_failures() {
    let user = make_user("b@example.com");
    let repo = Arc::new(MemoryRepo::new(2));
    repo.insert_user(user.clone()).await;

    let service = service(
        repo,
        Some(
            PasswordConfig::default()
                .with_max_failed_attempts(2)
                .with_lockout_duration_seconds(900),
        ),
    );

    service
        .set_password(user.id, "S0mething$trong!")
        .await
        .unwrap();

    let err1 = service
        .verify_login(&user.email, "wrong")
        .await
        .unwrap_err();
    assert!(matches!(err1, PasswordAuthError::WrongPassword));

    // The attempt that trips the lockout answers like any other wrong password.
    let err2 = service
        .verify_login(&user.email, "wrong")
        .await
        .unwrap_err();
    assert!(matches!(err2, PasswordAuthError::WrongPassword));

    let err3 = service
        .verify_login(&user.email, "S0mething$trong!")
        .await
        .unwrap_err();
    assert!(matches!(err3, PasswordAuthError::AccountLocked { .. }));
}

#[tokio::test]
async fn rate_limit_blocks_login_attempts() {
    let user = make_user("c@example.com");
    let repo = Arc::new(MemoryRepo::new(10));
    repo.insert_user(user.clone()).await;

    let service = service(
        repo,
        Some(
            PasswordConfig::default()
                .with_rate_limit_max_attempts(1)
                .with_rate_limit_window_seconds(3600),
        ),
    );

    service
        .set_password(user.id, "S0mething$trong!")
        .await
        .unwrap();

    let ip = "1.2.3.4";

    let ok = service
        .verify_login_with_context(&user.email, "S0mething$trong!", Some(ip))
        .await
        .unwrap();
    assert_eq!(ok.id, user.id);

    let err = service
        .verify_login_with_context(&user.email, "S0mething$trong!", Some(ip))
        .await
        .unwrap_err();
    assert!(matches!(err, PasswordAuthError::RateLimited { .. }));
}

#[tokio::test]
async fn email_only_rate_limit_trips_under_ip_rotation() {
    let user = make_user("d@example.com");
    let repo = Arc::new(MemoryRepo::new(100));
    repo.insert_user(user.clone()).await;

    let service = service(
        repo,
        Some(
            PasswordConfig::default()
                .with_max_failed_attempts(100)
                .with_rate_limit_max_attempts(100)
                .with_rate_limit_email_max_attempts(3)
                .with_rate_limit_window_seconds(3600),
        ),
    );

    service
        .set_password(user.id, "S0mething$trong!")
        .await
        .unwrap();

    // A fresh IP per request gets a fresh `email:ip` counter, so only the
    // email-only backstop can bound this.
    for n in 0..3 {
        let ip = format!("10.0.0.{}", n);
        let _ = service
            .verify_login_with_context(&user.email, "wrong", Some(&ip))
            .await;
    }

    let err = service
        .verify_login_with_context(&user.email, "S0mething$trong!", Some("10.0.0.99"))
        .await
        .unwrap_err();
    assert!(matches!(err, PasswordAuthError::RateLimited { .. }));
}
