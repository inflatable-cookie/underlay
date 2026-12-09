#[derive(Debug, thiserror::Error)]
pub enum OAuthServiceError {
    #[error("invalid oauth configuration")]
    InvalidConfig,
    #[error("oauth exchange failed")]
    ExchangeFailed,
    #[error("oauth userinfo failed")]
    UserInfoFailed,
    #[error("oauth refresh failed")]
    RefreshFailed,
}

crate::impl_auth_error_from!(OAuthServiceError, err, {
    OAuthServiceError::InvalidConfig => {
        crate::AuthError::Internal("invalid oauth configuration".into())
    }
    OAuthServiceError::ExchangeFailed => crate::AuthError::OAuthError("exchange failed".into()),
    OAuthServiceError::UserInfoFailed => crate::AuthError::OAuthError("userinfo failed".into()),
    OAuthServiceError::RefreshFailed => crate::AuthError::OAuthTokenRefreshFailed,
});
