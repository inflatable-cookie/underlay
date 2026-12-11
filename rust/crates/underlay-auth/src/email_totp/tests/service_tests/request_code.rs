use chrono::{Duration, Utc};

use super::super::{EmailTotpConfig, EmailTotpError, EmailTotpSender, EmailTotpService};
use super::support::{
    default_rate_limit, MockCodeRepo, MockCodeRepoState, MockSender, MockSessionRepo,
    MockSessionRepoState,
};
use crate::email_totp::error::EmailTotpResult;
use crate::email_totp::repository::{EmailTotpCodeRepository, RateLimitStatus};

#[tokio::test]
async fn request_code_returns_rate_limited_when_limit_hit() {
    let code_repo = MockCodeRepo::new(MockCodeRepoState {
        rate_limit: RateLimitStatus {
            send_count: 10,
            attempt_count: 10,
            is_limited: true,
        },
        ..Default::default()
    });
    let service = EmailTotpService::new(
        code_repo,
        MockSessionRepo::new(MockSessionRepoState::default()),
        MockSender::new(),
        EmailTotpConfig::default(),
    );

    let err = service
        .request_code("user-1", "u@example.com", "login")
        .await
        .expect_err("rate limited requests should fail");
    assert!(matches!(err, EmailTotpError::RateLimited));
}

#[tokio::test]
async fn request_code_stores_hash_and_sends_email() {
    let code_repo = MockCodeRepo::new(MockCodeRepoState {
        rate_limit: default_rate_limit(),
        ..Default::default()
    });
    let sender = MockSender::new();
    let service = EmailTotpService::new(
        code_repo,
        MockSessionRepo::new(MockSessionRepoState::default()),
        sender,
        EmailTotpConfig::default(),
    );

    let expires_at = service
        .request_code("user-1", "u@example.com", "login")
        .await
        .expect("request should succeed");

    assert!(expires_at > Utc::now() - Duration::seconds(1));
    let state = service.code_repository.state.lock().expect("lock");
    assert_eq!(state.stored.len(), 1);
    assert_eq!(state.increment_send_calls, 1);
    assert_eq!(state.stored[0].0, "user-1");
    assert_eq!(state.stored[0].1, "u@example.com");
}

/// Repository that reports the live send count, as a real store would, and
/// can hold every `check_rate_limit` call at a barrier so concurrent requests
/// all reach the check before any of them sends.
struct CappedCodeRepo {
    sends: std::sync::Mutex<i32>,
    check_gate: Option<tokio::sync::Barrier>,
}

#[async_trait::async_trait]
impl EmailTotpCodeRepository for CappedCodeRepo {
    async fn check_rate_limit(
        &self,
        _user_id: &str,
        _purpose: &str,
        max_per_hour: i32,
    ) -> EmailTotpResult<RateLimitStatus> {
        if let Some(gate) = &self.check_gate {
            gate.wait().await;
        }
        let send_count = *self.sends.lock().expect("lock");
        Ok(RateLimitStatus {
            send_count,
            attempt_count: 0,
            is_limited: send_count > max_per_hour,
        })
    }

    async fn increment_send_count(&self, _user_id: &str, _purpose: &str) -> EmailTotpResult<()> {
        *self.sends.lock().expect("lock") += 1;
        Ok(())
    }

    async fn store_code(
        &self,
        _user_id: &str,
        _email: &str,
        _code_hash: &str,
        _purpose: &str,
        _expires_at: chrono::DateTime<Utc>,
        _max_attempts: i32,
    ) -> EmailTotpResult<String> {
        Ok("code-id".to_string())
    }

    async fn get_active_code(
        &self,
        _user_id: &str,
        _purpose: &str,
    ) -> EmailTotpResult<Option<crate::email_totp::repository::StoredCode>> {
        Ok(None)
    }

    async fn increment_attempts(&self, _code_id: &str) -> EmailTotpResult<i32> {
        Ok(0)
    }

    async fn mark_code_used(&self, _code_id: &str) -> EmailTotpResult<bool> {
        Ok(false)
    }
}

struct FailingSender {
    calls: std::sync::Mutex<usize>,
}

#[async_trait::async_trait]
impl EmailTotpSender for FailingSender {
    async fn send_code(
        &self,
        _to_email: &str,
        _code: &str,
        _purpose: &str,
        _expiry_minutes: i32,
    ) -> EmailTotpResult<()> {
        *self.calls.lock().expect("lock") += 1;
        Err(EmailTotpError::EmailSendFailed(
            "smtp unavailable".to_string(),
        ))
    }
}

#[tokio::test]
async fn concurrent_request_code_calls_send_at_most_the_hourly_cap() {
    let max = EmailTotpConfig::default().max_codes_per_hour();
    let service = std::sync::Arc::new(EmailTotpService::new(
        CappedCodeRepo {
            sends: std::sync::Mutex::new(0),
            check_gate: Some(tokio::sync::Barrier::new(20)),
        },
        MockSessionRepo::new(MockSessionRepoState::default()),
        MockSender::new(),
        EmailTotpConfig::default(),
    ));

    let handles: Vec<_> = (0..20)
        .map(|_| {
            let service = std::sync::Arc::clone(&service);
            tokio::spawn(async move {
                service
                    .request_code("user-1", "u@example.com", "login")
                    .await
            })
        })
        .collect();
    for handle in handles {
        let _ = handle.await.expect("task should not panic");
    }

    let sent = service.email_sender.state.lock().expect("lock").sent.len();
    assert!(
        sent <= max as usize,
        "20 concurrent requests sent {sent} emails; the hourly cap is {max}"
    );
}

#[tokio::test]
async fn request_code_counts_failed_sends_against_the_cap() {
    let service = EmailTotpService::new(
        CappedCodeRepo {
            sends: std::sync::Mutex::new(0),
            check_gate: None,
        },
        MockSessionRepo::new(MockSessionRepoState::default()),
        FailingSender {
            calls: std::sync::Mutex::new(0),
        },
        EmailTotpConfig::default().with_max_codes_per_hour(2),
    );

    for _ in 0..2 {
        let err = service
            .request_code("user-1", "u@example.com", "login")
            .await
            .expect_err("send is configured to fail");
        assert!(matches!(err, EmailTotpError::EmailSendFailed(_)));
    }

    let err = service
        .request_code("user-1", "u@example.com", "login")
        .await
        .expect_err("third request must hit the cap");
    assert!(matches!(err, EmailTotpError::RateLimited));
    assert_eq!(*service.email_sender.calls.lock().expect("lock"), 2);
}
