#[derive(Debug, thiserror::Error)]
pub enum WebAuthnError {
    #[error("invalid webauthn configuration")]
    InvalidConfig,
    #[error("passkey registration failed")]
    RegistrationFailed,
    #[error("passkey authentication failed")]
    AuthenticationFailed,
    #[error("passkey counter regression")]
    CounterRegression,
    #[error("invalid passkey encoding")]
    InvalidPasskeyEncoding,
}

crate::impl_auth_error_from!(WebAuthnError, err, {
    WebAuthnError::InvalidConfig => {
        crate::AuthError::Internal("invalid webauthn configuration".into())
    }
    WebAuthnError::RegistrationFailed => crate::AuthError::PassKeyRegistrationFailed,
    WebAuthnError::AuthenticationFailed => crate::AuthError::PassKeyAuthenticationFailed,
    WebAuthnError::CounterRegression => crate::AuthError::PassKeyCounterRegression,
    WebAuthnError::InvalidPasskeyEncoding => {
        crate::AuthError::BadRequest("invalid passkey encoding".into())
    }
});
