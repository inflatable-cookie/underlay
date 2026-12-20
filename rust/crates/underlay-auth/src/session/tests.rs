use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::jwt::{token_fingerprint, JwtConfig, JwtService};
use crate::{AuthError, AuthResult};
use async_trait::async_trait;
use tokio::sync::{Barrier, Notify};
use underlay_core::Uuid;

use crate::session::repository::{AccountProvider, AccountState, AccountStatus, SessionRepository};
use crate::session::service::SessionService;
use crate::session::types::{SessionFingerprint, SessionRecord};

struct InMemoryRepo {
    sessions: Mutex<HashMap<Uuid, SessionRecord>>,
    revoke_calls: Mutex<Vec<(Uuid, String)>>,
    rotation_barrier: Option<Barrier>,
    rotation_notification: Option<Arc<Notify>>,
    revoke_wait_for_rotation: Mutex<Option<Arc<Notify>>>,
}

impl InMemoryRepo {
    fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            revoke_calls: Mutex::new(Vec::new()),
            rotation_barrier: None,
            rotation_notification: None,
            revoke_wait_for_rotation: Mutex::new(None),
        }
    }
}

#[async_trait]
impl SessionRepository for InMemoryRepo {
    async fn get_session(&self, session_id: Uuid) -> AuthResult<Option<SessionRecord>> {
        Ok(self.sessions.lock().unwrap().get(&session_id).cloned())
    }

    async fn insert_session(&self, session: &SessionRecord) -> AuthResult<()> {
        self.sessions
            .lock()
            .unwrap()
            .insert(session.id, session.clone());
        Ok(())
    }

    async fn rotate_session_if_current(
        &self,
        session: &SessionRecord,
        expected_refresh_token_id: Uuid,
        expected_refresh_token_version: i32,
    ) -> AuthResult<bool> {
        if let Some(barrier) = &self.rotation_barrier {
            barrier.wait().await;
        }
        let mut sessions = self.sessions.lock().unwrap();
        let Some(current) = sessions.get(&session.id) else {
            return Ok(false);
        };
        if !current.is_active
            || current.refresh_token_id != expected_refresh_token_id
            || current.refresh_token_version != expected_refresh_token_version
        {
            return Ok(false);
        }
        sessions.insert(session.id, session.clone());
        drop(sessions);
        if let Some(notification) = &self.rotation_notification {
            notification.notify_one();
        }
        Ok(true)
    }

    async fn revoke_session(&self, session_id: Uuid, reason: &str) -> AuthResult<()> {
        self.revoke_calls
            .lock()
            .unwrap()
            .push((session_id, reason.to_string()));
        if let Some(session) = self.sessions.lock().unwrap().get_mut(&session_id) {
            session.is_active = false;
        }
        Ok(())
    }

    async fn revoke_session_if_current(
        &self,
        expected: &SessionRecord,
        reason: &str,
    ) -> AuthResult<bool> {
        let rotation_notification = self.revoke_wait_for_rotation.lock().unwrap().take();
        if let Some(notification) = rotation_notification {
            notification.notified().await;
        }

        let mut sessions = self.sessions.lock().unwrap();
        let Some(current) = sessions.get_mut(&expected.id) else {
            return Ok(false);
        };
        if !current.is_active
            || current.user_id != expected.user_id
            || current.refresh_token_fingerprint != expected.refresh_token_fingerprint
            || current.refresh_token_id != expected.refresh_token_id
            || current.refresh_token_version != expected.refresh_token_version
        {
            return Ok(false);
        }
        current.is_active = false;
        current.revoked_at = Some(chrono::Utc::now());
        current.revoked_reason = Some(reason.to_string());
        Ok(true)
    }

    async fn list_sessions_for_user(&self, user_id: Uuid) -> AuthResult<Vec<SessionRecord>> {
        Ok(self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.user_id == user_id)
            .cloned()
            .collect())
    }

    async fn revoke_all_sessions_for_user(&self, user_id: Uuid, reason: &str) -> AuthResult<u64> {
        let mut count = 0;
        for session in self.sessions.lock().unwrap().values_mut() {
            if session.user_id == user_id && session.is_active {
                session.is_active = false;
                count += 1;
                self.revoke_calls
                    .lock()
                    .unwrap()
                    .push((session.id, reason.to_string()));
            }
        }
        Ok(count)
    }
}

struct StaticAccounts {
    status: AccountStatus,
    roles: Vec<String>,
}

#[async_trait]
impl AccountProvider for StaticAccounts {
    async fn account_state(&self, _user_id: Uuid) -> AuthResult<Option<AccountState>> {
        Ok(Some(AccountState {
            status: self.status,
            roles: self.roles.clone(),
        }))
    }
}

struct SharedAccounts {
    state: Arc<Mutex<AccountState>>,
}

impl SharedAccounts {
    fn new(status: AccountStatus, roles: &[&str]) -> (Self, Arc<Mutex<AccountState>>) {
        let state = Arc::new(Mutex::new(AccountState {
            status,
            roles: roles.iter().map(|s| s.to_string()).collect(),
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

#[async_trait]
impl AccountProvider for SharedAccounts {
    async fn account_state(&self, _user_id: Uuid) -> AuthResult<Option<AccountState>> {
        Ok(Some(self.state.lock().unwrap().clone()))
    }
}

fn service_with(
    status: AccountStatus,
    roles: &[&str],
) -> (SessionService<InMemoryRepo, StaticAccounts>, JwtService) {
    let (config, _) = JwtConfig::generate().unwrap();
    let jwt = JwtService::new(config).unwrap();
    let accounts = StaticAccounts {
        status,
        roles: roles.iter().map(|s| s.to_string()).collect(),
    };
    (
        SessionService::new(jwt.clone(), InMemoryRepo::new(), accounts),
        jwt,
    )
}

#[tokio::test]
async fn refresh_rotates_and_applies_fresh_roles() {
    let (service, _jwt) = service_with(AccountStatus::Active, &["admin"]);
    let user_id = Uuid::new_v7();
    let (tokens, session) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    let outcome = service.refresh(&tokens.refresh_token, None).await.unwrap();

    assert_eq!(outcome.session.id, session.id);
    assert_eq!(outcome.roles, vec!["admin".to_string()]);
    assert_eq!(outcome.session.roles, vec!["admin".to_string()]);
    assert_ne!(outcome.tokens.refresh_token, tokens.refresh_token);
    assert!(outcome.session.refresh_token_version > 1);
}

#[tokio::test]
async fn refresh_revokes_suspended_accounts_session() {
    let (service, _jwt) = service_with(AccountStatus::Suspended, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    assert!(service
        .verify_access_principal(&tokens.access_token)
        .await
        .is_ok());
    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::AccountSuspended));
    assert!(matches!(
        service.verify_access_principal(&tokens.access_token).await,
        Err(AuthError::SessionRevoked)
    ));
}

#[tokio::test]
async fn refresh_revokes_deleted_accounts_session() {
    let (service, _jwt) = service_with(AccountStatus::Deleted, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    assert!(service
        .verify_access_principal(&tokens.access_token)
        .await
        .is_ok());
    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::AccountDeleted));
    assert!(matches!(
        service.verify_access_principal(&tokens.access_token).await,
        Err(AuthError::SessionRevoked)
    ));
}

struct MissingAccounts;

#[async_trait]
impl AccountProvider for MissingAccounts {
    async fn account_state(&self, _user_id: Uuid) -> AuthResult<Option<AccountState>> {
        Ok(None)
    }
}

#[tokio::test]
async fn refresh_revokes_session_when_account_is_missing() {
    let (config, _) = JwtConfig::generate().unwrap();
    let jwt = JwtService::new(config).unwrap();
    let service = SessionService::new(jwt, InMemoryRepo::new(), MissingAccounts);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    assert!(service
        .verify_access_principal(&tokens.access_token)
        .await
        .is_ok());

    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::UserNotFound));
    assert!(matches!(
        service.verify_access_principal(&tokens.access_token).await,
        Err(AuthError::SessionRevoked)
    ));
    assert!(service
        .list_sessions_for_user(user_id)
        .await
        .unwrap()
        .iter()
        .all(|s| !s.is_active));
}

#[test]
fn session_service_config_accessors_and_builders() {
    let default_cfg = crate::session::SessionServiceConfig::new();
    assert_eq!(
        default_cfg.absolute_session_timeout(),
        Duration::from_secs(30 * 24 * 60 * 60)
    );
    assert!(!default_cfg.refresh_fingerprint_strict());
    assert_eq!(default_cfg.refresh_replay_window(), Duration::from_secs(10));

    let custom = default_cfg
        .with_absolute_session_timeout(Duration::from_secs(600))
        .with_refresh_fingerprint_strict(true)
        .with_refresh_replay_window(Duration::from_secs(5));
    assert_eq!(custom.absolute_session_timeout(), Duration::from_secs(600));
    assert!(custom.refresh_fingerprint_strict());
    assert_eq!(custom.refresh_replay_window(), Duration::from_secs(5));

    let disabled = custom.clone().with_refresh_replay_window(Duration::ZERO);
    assert_eq!(disabled.refresh_replay_window(), Duration::ZERO);

    let clamped = custom.with_refresh_replay_window(Duration::from_secs(3600));
    assert_eq!(clamped.refresh_replay_window(), Duration::from_secs(60));
}

#[tokio::test]
async fn previous_refresh_token_inside_window_returns_current_token() {
    let (service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, session) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();
    let stored_before = service
        .list_sessions_for_user(user_id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == session.id)
        .unwrap();
    let replay = service.refresh(&tokens.refresh_token, None).await.unwrap();

    assert_eq!(replay.session.id, session.id);
    assert_eq!(
        replay.tokens.refresh_token, rotated.tokens.refresh_token,
        "replay must return the current refresh token, not a further rotation"
    );
    assert_eq!(replay.session.refresh_token_version, 2);
    assert_eq!(
        replay.session.refresh_token_id,
        rotated.session.refresh_token_id
    );
    assert_ne!(replay.tokens.access_token, rotated.tokens.access_token);
    assert_eq!(
        service
            .verify_access_principal(&replay.tokens.access_token)
            .await
            .unwrap()
            .0,
        user_id
    );

    // Nothing was written to the session by the replay.
    let stored = service
        .list_sessions_for_user(user_id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == session.id)
        .unwrap();
    assert_eq!(stored.refresh_token_version, 2);
    assert_eq!(stored.refresh_token_id, rotated.session.refresh_token_id);
    assert_eq!(stored.updated_at, stored_before.updated_at);
    assert_eq!(stored.last_used_at, stored_before.last_used_at);
    assert!(stored.is_active);
}

#[tokio::test]
async fn replay_keeps_reply_aligned_with_stored_roles() {
    let (accounts, state) = SharedAccounts::new(AccountStatus::Active, &["user"]);
    let (config, _) = JwtConfig::generate().unwrap();
    let service = SessionService::new(
        JwtService::new(config).unwrap(),
        InMemoryRepo::new(),
        accounts,
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();
    service.refresh(&tokens.refresh_token, None).await.unwrap();

    // The account roles change, but a replay writes nothing to storage.
    state.lock().unwrap().roles = vec!["admin".to_string()];
    let replay = service.refresh(&tokens.refresh_token, None).await.unwrap();
    assert_eq!(replay.roles, vec!["user".to_string()]);
    assert_eq!(replay.session.roles, vec!["user".to_string()]);
    assert_eq!(
        service
            .verify_access_principal(&replay.tokens.access_token)
            .await
            .unwrap()
            .1,
        vec!["user".to_string()]
    );

    // The next real rotation persists and propagates the updated roles.
    let rotated = service
        .refresh(&replay.tokens.refresh_token, None)
        .await
        .unwrap();
    assert_eq!(rotated.roles, vec!["admin".to_string()]);
    assert_eq!(rotated.session.roles, vec!["admin".to_string()]);
    assert_eq!(
        service
            .verify_access_principal(&tokens.access_token)
            .await
            .unwrap()
            .1,
        vec!["admin".to_string()]
    );
}

#[tokio::test]
async fn previous_refresh_token_rebuilds_across_a_second_boundary() {
    let (config, _) = JwtConfig::generate().unwrap();
    let lifetime_secs = config.refresh_token_lifetime().num_seconds();
    let jwt = JwtService::new(config).unwrap();
    let user_id = Uuid::new_v7();
    let session_id = Uuid::new_v7();

    let (previous_token, previous_claims) = jwt
        .issue_refresh_token(user_id, session_id, None, 1)
        .unwrap();

    // The current token's expiry is one second ahead of issued_at + lifetime,
    // as when issuance crosses a second boundary between the two clock reads.
    let expires_at_secs = chrono::Utc::now().timestamp() as u64 + lifetime_secs as u64 - 4;
    let issued_at_secs = expires_at_secs - lifetime_secs as u64 - 1;
    let current_token_id = Uuid::new_v7();
    let current_token = jwt
        .encode_refresh_token_with_values(
            user_id,
            session_id,
            current_token_id,
            Some(previous_claims.common.token_id),
            2,
            issued_at_secs,
            expires_at_secs,
        )
        .unwrap();
    let now = chrono::Utc::now();
    let record = SessionRecord {
        id: session_id,
        user_id,
        roles: vec!["user".to_string()],
        is_active: true,
        access_token_fingerprint: "unused".to_string(),
        refresh_token_fingerprint: token_fingerprint(&current_token),
        refresh_token_id: current_token_id,
        refresh_token_version: 2,
        access_token_expires_at: now + chrono::Duration::minutes(15),
        refresh_token_expires_at: chrono::DateTime::from_timestamp(expires_at_secs as i64, 0)
            .unwrap(),
        created_at: now,
        updated_at: now,
        last_used_at: now,
        ip_address: None,
        user_agent: None,
        revoked_reason: None,
        revoked_at: None,
    };
    let repo = InMemoryRepo::new();
    repo.insert_session(&record).await.unwrap();
    let service = SessionService::new(
        jwt,
        repo,
        StaticAccounts {
            status: AccountStatus::Active,
            roles: vec!["user".into()],
        },
    );

    let replay = service.refresh(&previous_token, None).await.unwrap();
    assert_eq!(replay.tokens.refresh_token, current_token);
    assert_eq!(replay.session.refresh_token_version, 2);
}

#[tokio::test]
async fn two_versions_back_refresh_token_ends_the_session() {
    let (service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    // v1 -> v2 -> v3.
    let v2 = service.refresh(&tokens.refresh_token, None).await.unwrap();
    let v3 = service
        .refresh(&v2.tokens.refresh_token, None)
        .await
        .unwrap();
    assert_eq!(v3.session.refresh_token_version, 3);

    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenInvalid));

    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(sessions.iter().all(|s| !s.is_active));
}

#[tokio::test]
async fn previous_refresh_token_after_window_ends_the_session() {
    let (mut service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    service = service.with_config(
        crate::session::SessionServiceConfig::default()
            .with_refresh_replay_window(Duration::from_secs(1)),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    service.refresh(&tokens.refresh_token, None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;

    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenInvalid));
    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(sessions.iter().all(|s| !s.is_active));
}

#[tokio::test]
async fn replaying_inside_window_does_not_extend_the_window() {
    let (mut service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    service = service.with_config(
        crate::session::SessionServiceConfig::default()
            .with_refresh_replay_window(Duration::from_secs(2)),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let replay = service.refresh(&tokens.refresh_token, None).await.unwrap();
    assert_eq!(replay.tokens.refresh_token, rotated.tokens.refresh_token);

    tokio::time::sleep(Duration::from_millis(1800)).await;
    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenInvalid));
    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(sessions.iter().all(|s| !s.is_active));
}

#[tokio::test]
async fn thief_replaying_inside_window_is_caught_after_it() {
    let (mut service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    service = service.with_config(
        crate::session::SessionServiceConfig::default()
            .with_refresh_replay_window(Duration::from_secs(2)),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();
    // A stolen previous token is accepted inside the window.
    let stolen = service.refresh(&tokens.refresh_token, None).await.unwrap();
    assert_eq!(stolen.tokens.refresh_token, rotated.tokens.refresh_token);

    // After the window it is caught and the session family ends.
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenInvalid));
    assert!(matches!(
        service
            .verify_access_principal(&rotated.tokens.access_token)
            .await,
        Err(AuthError::SessionRevoked)
    ));
}

#[tokio::test]
async fn concurrent_refresh_cas_loss_re_reads_and_succeeds() {
    let (config, _) = JwtConfig::generate().unwrap();
    let mut repo = InMemoryRepo::new();
    // Both refreshes must reach rotation before either writes a new token.
    repo.rotation_barrier = Some(Barrier::new(2));
    let service = SessionService::new(
        JwtService::new(config).unwrap(),
        repo,
        StaticAccounts {
            status: AccountStatus::Active,
            roles: vec!["user".into()],
        },
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".into()], None)
        .await
        .unwrap();

    let (first, second) = tokio::join!(
        service.refresh(&tokens.refresh_token, None),
        service.refresh(&tokens.refresh_token, None),
    );
    let winner = first.expect("first refresh should succeed");
    let loser = second.expect("loser should re-read and take the replay path");

    assert_eq!(winner.session.refresh_token_version, 2);
    assert_eq!(loser.session.refresh_token_version, 2);
    assert_eq!(
        loser.tokens.refresh_token, winner.tokens.refresh_token,
        "both racers must converge on the same current refresh token"
    );
    assert_eq!(
        service
            .verify_access_principal(&loser.tokens.access_token)
            .await
            .unwrap()
            .0,
        user_id
    );
    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(sessions.iter().all(|s| s.is_active));
}

#[tokio::test]
async fn zero_replay_window_cas_loss_keeps_winners_session_active() {
    let (config, _) = JwtConfig::generate().unwrap();
    let mut repo = InMemoryRepo::new();
    repo.rotation_barrier = Some(Barrier::new(2));
    let service = SessionService::new(
        JwtService::new(config).unwrap(),
        repo,
        StaticAccounts {
            status: AccountStatus::Active,
            roles: vec!["user".into()],
        },
    )
    .with_config(
        crate::session::SessionServiceConfig::default().with_refresh_replay_window(Duration::ZERO),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".into()], None)
        .await
        .unwrap();

    let (first, second) = tokio::join!(
        service.refresh(&tokens.refresh_token, None),
        service.refresh(&tokens.refresh_token, None),
    );
    let (winner, loser_err) = match (first, second) {
        (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
        (Ok(_), Ok(_)) | (Err(_), Err(_)) => {
            panic!("expected one rotation winner and one CAS loser")
        }
    };
    assert!(matches!(loser_err, AuthError::TokenInvalid));
    assert_eq!(winner.session.refresh_token_version, 2);

    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(
        sessions.iter().all(|s| s.is_active),
        "a CAS loss with the replay window off must not revoke the winner"
    );
    assert_eq!(
        service
            .verify_access_principal(&winner.tokens.access_token)
            .await
            .unwrap()
            .0,
        user_id
    );
}

#[tokio::test]
async fn zero_replay_window_keeps_old_refresh_behaviour() {
    let (mut service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    service = service.with_config(
        crate::session::SessionServiceConfig::default().with_refresh_replay_window(Duration::ZERO),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    // Current-token rotation still works when the replay window is off.
    service.refresh(&tokens.refresh_token, None).await.unwrap();

    // The superseded token is reuse and revokes the family as before.
    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        AuthError::TokenInvalid | AuthError::TokenFingerprintMismatch
    ));
    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(sessions.iter().all(|s| !s.is_active));
}

#[tokio::test]
async fn replay_fingerprint_mismatch_refuses_without_revoking() {
    let (service, jwt) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, session) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();
    service.refresh(&tokens.refresh_token, None).await.unwrap();

    let stored = service
        .list_sessions_for_user(user_id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == session.id)
        .unwrap();

    // Simulate a configured refresh lifetime change between issuance and
    // replay: rebuilding the current token no longer matches the stored
    // fingerprint.
    let changed_config = jwt.config().clone().with_refresh_token_lifetime_days(1);
    let repo = InMemoryRepo::new();
    repo.insert_session(&stored).await.unwrap();
    let changed_service = SessionService::new(
        JwtService::new(changed_config).unwrap(),
        repo,
        StaticAccounts {
            status: AccountStatus::Active,
            roles: vec!["user".into()],
        },
    );

    let err = changed_service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenFingerprintMismatch));

    let sessions = changed_service
        .list_sessions_for_user(user_id)
        .await
        .unwrap();
    assert!(
        sessions.iter().all(|s| s.is_active),
        "a rebuild fingerprint mismatch must not end the session"
    );
}

#[tokio::test]
async fn suspended_account_is_refused_on_replay_path() {
    let (accounts, state) = SharedAccounts::new(AccountStatus::Active, &["user"]);
    let (config, _) = JwtConfig::generate().unwrap();
    let service = SessionService::new(
        JwtService::new(config).unwrap(),
        InMemoryRepo::new(),
        accounts,
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();
    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();

    state.lock().unwrap().status = AccountStatus::Suspended;

    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::AccountSuspended));
    assert!(matches!(
        service
            .verify_access_principal(&rotated.tokens.access_token)
            .await,
        Err(AuthError::SessionRevoked)
    ));
    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(sessions.iter().all(|s| !s.is_active));
}

#[tokio::test]
async fn deleted_account_is_refused_on_replay_path() {
    let (accounts, state) = SharedAccounts::new(AccountStatus::Active, &["user"]);
    let (config, _) = JwtConfig::generate().unwrap();
    let service = SessionService::new(
        JwtService::new(config).unwrap(),
        InMemoryRepo::new(),
        accounts,
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();
    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();

    state.lock().unwrap().status = AccountStatus::Deleted;

    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::AccountDeleted));
    assert!(matches!(
        service
            .verify_access_principal(&rotated.tokens.access_token)
            .await,
        Err(AuthError::SessionRevoked)
    ));
    let sessions = service.list_sessions_for_user(user_id).await.unwrap();
    assert!(sessions.iter().all(|s| !s.is_active));
}

#[tokio::test]
async fn logout_accepts_the_immediately_previous_refresh_token_inside_the_window() {
    let (service, _) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service.create_session(user_id, vec![], None).await.unwrap();
    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();

    service.logout(&tokens.refresh_token).await.unwrap();
    for access_token in [&tokens.access_token, &rotated.tokens.access_token] {
        assert!(matches!(
            service.verify_access_principal(access_token).await,
            Err(AuthError::SessionRevoked)
        ));
    }
    assert!(matches!(
        service.logout(&rotated.tokens.refresh_token).await,
        Err(AuthError::SessionRevoked)
    ));

    let current_user_id = Uuid::new_v7();
    let (current_tokens, _) = service
        .create_session(current_user_id, vec![], None)
        .await
        .unwrap();
    service.logout(&current_tokens.refresh_token).await.unwrap();
}

#[tokio::test]
async fn logout_refuses_two_versions_back_and_zero_window_tokens() {
    let (service, _) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service.create_session(user_id, vec![], None).await.unwrap();
    let v2 = service.refresh(&tokens.refresh_token, None).await.unwrap();
    let v3 = service
        .refresh(&v2.tokens.refresh_token, None)
        .await
        .unwrap();
    assert!(matches!(
        service.logout(&tokens.refresh_token).await,
        Err(AuthError::TokenInvalid)
    ));
    assert!(service
        .verify_access_principal(&v3.tokens.access_token)
        .await
        .is_ok());

    let (service, _) = service_with(AccountStatus::Active, &["user"]);
    let service = service.with_config(
        crate::session::SessionServiceConfig::default().with_refresh_replay_window(Duration::ZERO),
    );
    let zero_user_id = Uuid::new_v7();
    let (zero_tokens, _) = service
        .create_session(zero_user_id, vec![], None)
        .await
        .unwrap();
    let zero_rotated = service
        .refresh(&zero_tokens.refresh_token, None)
        .await
        .unwrap();
    assert!(matches!(
        service.logout(&zero_tokens.refresh_token).await,
        Err(AuthError::TokenInvalid)
    ));
    assert!(service
        .verify_access_principal(&zero_rotated.tokens.access_token)
        .await
        .is_ok());
}

#[tokio::test]
async fn logout_refuses_the_previous_token_outside_the_window() {
    let (service, _) = service_with(AccountStatus::Active, &["user"]);
    let service = service.with_config(
        crate::session::SessionServiceConfig::default()
            .with_refresh_replay_window(Duration::from_secs(1)),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service.create_session(user_id, vec![], None).await.unwrap();
    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();

    tokio::time::sleep(Duration::from_millis(1_100)).await;

    assert!(matches!(
        service.logout(&tokens.refresh_token).await,
        Err(AuthError::TokenInvalid)
    ));
    assert!(service
        .verify_access_principal(&rotated.tokens.access_token)
        .await
        .is_ok());
}

#[tokio::test]
async fn logout_re_reads_and_revokes_after_a_concurrent_rotation() {
    let (config, _) = JwtConfig::generate().unwrap();
    let rotation_notification = Arc::new(Notify::new());
    let mut repo = InMemoryRepo::new();
    repo.rotation_notification = Some(Arc::clone(&rotation_notification));
    *repo.revoke_wait_for_rotation.lock().unwrap() = Some(Arc::clone(&rotation_notification));
    let service = SessionService::new(
        JwtService::new(config).unwrap(),
        repo,
        StaticAccounts {
            status: AccountStatus::Active,
            roles: vec!["user".into()],
        },
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".into()], None)
        .await
        .unwrap();
    let v2 = service.refresh(&tokens.refresh_token, None).await.unwrap();
    // Consume the notification from the setup rotation before starting the
    // race. The next rotation releases logout's first conditional revoke.
    rotation_notification.notified().await;

    let (logout, v3) = tokio::join!(
        service.logout(&v2.tokens.refresh_token),
        service.refresh(&v2.tokens.refresh_token, None),
    );
    let v3 = v3.unwrap();
    logout.unwrap();

    for access_token in [&v2.tokens.access_token, &v3.tokens.access_token] {
        assert!(matches!(
            service.verify_access_principal(access_token).await,
            Err(AuthError::SessionRevoked)
        ));
    }
}

#[tokio::test]
async fn absolute_timeout_revokes_session() {
    let (mut service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    service = service.with_config(
        crate::session::SessionServiceConfig::default()
            .with_absolute_session_timeout(Duration::from_secs(0)),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    let err = service
        .refresh(&tokens.refresh_token, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::SessionExpired));
}

#[tokio::test]
async fn strict_fingerprint_mode_rejects_mismatch() {
    let (mut service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    service = service.with_config(
        crate::session::SessionServiceConfig::default().with_refresh_fingerprint_strict(true),
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(
            user_id,
            vec!["user".to_string()],
            Some(SessionFingerprint::new(
                Some("10.0.0.1".to_string()),
                Some("agent-a".to_string()),
            )),
        )
        .await
        .unwrap();

    let err = service
        .refresh(
            &tokens.refresh_token,
            Some(SessionFingerprint::new(
                Some("10.0.0.2".to_string()),
                Some("agent-a".to_string()),
            )),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::TokenFingerprintMismatch));
}

#[tokio::test]
async fn advisory_fingerprint_mode_allows_mismatch() {
    let (service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(
            user_id,
            vec!["user".to_string()],
            Some(SessionFingerprint::new(Some("10.0.0.1".to_string()), None)),
        )
        .await
        .unwrap();

    let outcome = service
        .refresh(
            &tokens.refresh_token,
            Some(SessionFingerprint::new(Some("10.0.0.2".to_string()), None)),
        )
        .await;
    assert!(outcome.is_ok());
}

#[tokio::test]
async fn older_access_token_works_after_refresh_and_carries_updated_roles() {
    let (accounts, state) = SharedAccounts::new(AccountStatus::Active, &["user"]);
    let (config, _) = JwtConfig::generate().unwrap();
    let service = SessionService::new(
        JwtService::new(config).unwrap(),
        InMemoryRepo::new(),
        accounts,
    );
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    assert_eq!(
        service
            .verify_access_principal(&tokens.access_token)
            .await
            .unwrap(),
        (user_id, vec!["user".to_string()])
    );

    state.lock().unwrap().roles = vec!["admin".to_string()];
    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();

    // The old access token keeps working, but reports the updated session
    // roles rather than the stale roles baked into its claims.
    let (subject, roles) = service
        .verify_access_principal(&tokens.access_token)
        .await
        .unwrap();
    assert_eq!(subject, user_id);
    assert_eq!(roles, vec!["admin".to_string()]);
    assert_eq!(
        service
            .verify_access_principal(&rotated.tokens.access_token)
            .await
            .unwrap()
            .1,
        vec!["admin".to_string()]
    );
}

#[tokio::test]
async fn older_access_token_stops_on_logout_and_revoke() {
    let (service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, session) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();
    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();

    assert!(service
        .verify_access_principal(&tokens.access_token)
        .await
        .is_ok());

    service.logout(&rotated.tokens.refresh_token).await.unwrap();
    assert!(matches!(
        service.verify_access_principal(&tokens.access_token).await,
        Err(AuthError::SessionRevoked)
    ));

    // A second session shows explicit session revocation stops access too.
    let (tokens2, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();
    let rotated2 = service.refresh(&tokens2.refresh_token, None).await.unwrap();
    assert!(service
        .verify_access_principal(&tokens2.access_token)
        .await
        .is_ok());
    service
        .revoke_session_for_user(user_id, rotated2.session.id, "admin_revoke")
        .await
        .unwrap();
    assert!(matches!(
        service.verify_access_principal(&tokens2.access_token).await,
        Err(AuthError::SessionRevoked)
    ));
    let _ = session;
}

#[tokio::test]
async fn older_access_token_stops_after_password_change_revoke_all() {
    let (service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let (tokens, _) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();
    let rotated = service.refresh(&tokens.refresh_token, None).await.unwrap();

    assert!(service
        .verify_access_principal(&tokens.access_token)
        .await
        .is_ok());

    service
        .revoke_all_sessions_for_user(user_id, "password_changed")
        .await
        .unwrap();
    assert!(matches!(
        service.verify_access_principal(&tokens.access_token).await,
        Err(AuthError::SessionRevoked)
    ));
    assert!(matches!(
        service
            .verify_access_principal(&rotated.tokens.access_token)
            .await,
        Err(AuthError::SessionRevoked)
    ));
}

#[tokio::test]
async fn revoke_session_for_user_enforces_ownership() {
    let (service, _jwt) = service_with(AccountStatus::Active, &["user"]);
    let user_id = Uuid::new_v7();
    let other_id = Uuid::new_v7();
    let (_, session) = service
        .create_session(user_id, vec!["user".to_string()], None)
        .await
        .unwrap();

    let err = service
        .revoke_session_for_user(other_id, session.id, "test")
        .await
        .unwrap_err();
    assert!(matches!(err, AuthError::Forbidden));

    service
        .revoke_session_for_user(user_id, session.id, "test")
        .await
        .unwrap();
    assert!(service
        .list_sessions_for_user(user_id)
        .await
        .unwrap()
        .iter()
        .all(|s| !s.is_active));
}
