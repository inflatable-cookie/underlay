use serde::{Deserialize, Serialize};
use underlay_core::Uuid;
use webauthn_rs::prelude::{
    AuthenticationResult, CreationChallengeResponse, DiscoverableAuthentication,
    PasskeyAuthentication, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};

use crate::CredentialId;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPasskey {
    /// Base64url-encoded credential ID (safe for indexing).
    pub credential_id: String,

    /// JSON-encoded `webauthn_rs::prelude::Passkey`.
    pub passkey_json: String,

    /// The last known signature counter, if available.
    pub counter: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasskeySyncInfo {
    pub transports: Vec<String>,
    pub backup_eligible: bool,
    pub backup_state: bool,
    pub user_verified: bool,
}

#[derive(Debug, Clone)]
pub struct StoredPasskeyUpdate {
    pub stored_passkey: StoredPasskey,
    pub changed: bool,
}

#[cfg(feature = "attestation")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredAttestedPasskey {
    /// Base64url-encoded credential ID (safe for indexing).
    pub credential_id: String,

    /// JSON-encoded `webauthn_rs::prelude::AttestedPasskey`.
    pub attested_passkey_json: String,

    /// The last known signature counter, if available.
    pub counter: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartPasskeyRegistrationRequest {
    pub user_id: Uuid,
    pub user_name: String,
    pub display_name: String,
    pub exclude_credential_ids: Option<Vec<CredentialId>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartPasskeyRegistrationResponse {
    pub options: CreationChallengeResponse,

    /// Opaque identifier for server-side persistence between start/finish.
    pub state_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishPasskeyRegistrationRequest {
    pub state_id: String,
    pub credential: RegisterPublicKeyCredential,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishPasskeyRegistrationResponse {
    pub stored_passkey: StoredPasskey,
}

/// Server-side input for starting passkey authentication.
///
/// Load allowed credentials from trusted storage. This input cannot be
/// deserialized from an HTTP body.
///
/// ```compile_fail
/// use underlay_auth_webauthn::StartPasskeyAuthenticationRequest;
/// let _: StartPasskeyAuthenticationRequest = serde_json::from_str("{}").unwrap();
/// ```
#[derive(Debug, Clone, Serialize)]
pub struct StartPasskeyAuthenticationRequest {
    /// JSON-encoded `Passkey` values that are allowed for this authentication.
    ///
    /// For discoverable credentials, pass an empty list.
    pub allowed_credentials: Vec<String>,
}

/// Server-side state to persist until the matching authentication finish step.
#[derive(Debug, Clone)]
#[cfg_attr(
    feature = "danger-allow-state-serialisation",
    derive(Serialize, Deserialize)
)]
pub enum PasskeyAuthenticationState {
    /// The browser must select from credentials loaded for a known user.
    AllowListed(PasskeyAuthentication),
    /// The browser discovers the user's credential through conditional UI.
    Discoverable(DiscoverableAuthentication),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartPasskeyAuthenticationResponse {
    pub options: RequestChallengeResponse,

    /// Opaque identifier for server-side persistence between start/finish.
    pub state_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishPasskeyAuthenticationRequest {
    pub state_id: String,
    pub credential: PublicKeyCredential,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishPasskeyAuthenticationResponse {
    pub result: AuthenticationResult,
}

#[derive(Debug, Clone)]
pub struct WebAuthnConfig {
    rp_id: String,
    rp_origin: String,
    additional_rp_origins: Vec<String>,
    rp_name: String,
}

impl WebAuthnConfig {
    pub fn new(
        rp_id: impl Into<String>,
        rp_origin: impl Into<String>,
        rp_name: impl Into<String>,
    ) -> Self {
        Self {
            rp_id: rp_id.into(),
            rp_origin: rp_origin.into(),
            additional_rp_origins: Vec::new(),
            rp_name: rp_name.into(),
        }
    }

    /// Sets the additional, explicitly allowed relying party origins.
    pub fn with_additional_rp_origins(
        mut self,
        origins: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.additional_rp_origins = origins.into_iter().map(Into::into).collect();
        self
    }

    /// Returns the additional origins configured for this relying party.
    pub fn additional_rp_origins(&self) -> &[String] {
        &self.additional_rp_origins
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    pub fn rp_origin(&self) -> &str {
        &self.rp_origin
    }

    pub fn rp_name(&self) -> &str {
        &self.rp_name
    }
}
