//! Google OAuth2 provider implementation.

use std::sync::LazyLock;

use crate::AuthResult;
use oauth2::basic::BasicClient;
use oauth2::{
    AuthUrl, ClientId, ClientSecret, CsrfToken, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl,
    Scope, TokenUrl,
};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::oauth::{
    GoogleOAuthConfig, GoogleUserInfo, OAuthProvider, OAuthServiceError, OAuthStart, TokenSet,
};

const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO_ENDPOINT: &str = "https://openidconnect.googleapis.com/v1/userinfo";

static GOOGLE_AUTH_URL: LazyLock<AuthUrl> = LazyLock::new(|| {
    AuthUrl::new(GOOGLE_AUTH_ENDPOINT.to_string()).expect("static Google auth URL is valid")
});
static GOOGLE_OAUTH_TOKEN_URL: LazyLock<TokenUrl> = LazyLock::new(|| {
    TokenUrl::new(GOOGLE_TOKEN_ENDPOINT.to_string()).expect("static Google token URL is valid")
});
static GOOGLE_TOKEN_URL: LazyLock<Url> =
    LazyLock::new(|| Url::parse(GOOGLE_TOKEN_ENDPOINT).expect("static Google token URL is valid"));
static GOOGLE_USERINFO_URL: LazyLock<Url> = LazyLock::new(|| {
    Url::parse(GOOGLE_USERINFO_ENDPOINT).expect("static Google userinfo URL is valid")
});

#[derive(Clone, Serialize, Deserialize)]
struct GoogleTokenResponse {
    access_token: String,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    scope: Option<String>,
    token_type: Option<String>,
    id_token: Option<String>,
}

#[derive(Clone)]
pub struct GoogleOAuthService {
    http: reqwest::Client,
    token_url: Url,
    userinfo_url: Url,
    client_id: String,
    client_secret: String,
    redirect_uri: RedirectUrl,
    scopes: Vec<Scope>,
}

impl GoogleOAuthService {
    pub fn new(config: GoogleOAuthConfig) -> AuthResult<Self> {
        let (client_id, client_secret, redirect_uri, scopes) = config.into_parts();
        let redirect_uri =
            RedirectUrl::new(redirect_uri).map_err(|_| OAuthServiceError::InvalidConfig)?;
        let redirect_url = redirect_uri.url();
        let loopback = match redirect_url.host() {
            Some(Host::Domain(host)) => host == "localhost",
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        let secure_scheme =
            redirect_url.scheme() == "https" || (redirect_url.scheme() == "http" && loopback);
        if !secure_scheme
            || redirect_url.fragment().is_some()
            || !redirect_url.username().is_empty()
            || redirect_url.password().is_some()
        {
            return Err(OAuthServiceError::InvalidConfig.into());
        }

        let token_url = GOOGLE_TOKEN_URL.clone();
        let userinfo_url = GOOGLE_USERINFO_URL.clone();

        let scopes = if scopes.is_empty() {
            vec![
                Scope::new("openid".to_string()),
                Scope::new("email".to_string()),
                Scope::new("profile".to_string()),
            ]
        } else {
            scopes.into_iter().map(Scope::new).collect()
        };

        Ok(Self {
            // Timeouts and disabled redirects so a stalled or redirecting endpoint
            // cannot hang the request or leak credentials across hosts.
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .map_err(|_| OAuthServiceError::InvalidConfig)?,
            token_url,
            userinfo_url,
            client_id,
            client_secret,
            redirect_uri,
            scopes,
        })
    }

    pub fn from_env() -> AuthResult<Self> {
        let client_id =
            std::env::var("AUTH_GOOGLE_CLIENT_ID").map_err(|_| OAuthServiceError::InvalidConfig)?;
        let client_secret = std::env::var("AUTH_GOOGLE_CLIENT_SECRET")
            .map_err(|_| OAuthServiceError::InvalidConfig)?;
        let redirect_uri = std::env::var("AUTH_GOOGLE_REDIRECT_URI")
            .map_err(|_| OAuthServiceError::InvalidConfig)?;

        Self::new(GoogleOAuthConfig::new(
            client_id,
            client_secret,
            redirect_uri,
        ))
    }

    /// The same client, asking a scripted Google.
    #[cfg(all(feature = "accounts", any(test, feature = "testing")))]
    pub(crate) fn asking(mut self, google: &str, timeout: std::time::Duration) -> Self {
        self.token_url = Url::parse(&format!("{google}/token")).unwrap();
        self.userinfo_url = Url::parse(&format!("{google}/userinfo")).unwrap();
        self.http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .unwrap();
        self
    }

    fn to_tokenset(token: GoogleTokenResponse) -> TokenSet {
        TokenSet {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            id_token: token.id_token,
            expires_in_seconds: token.expires_in,
            scope: token.scope,
            token_type: token.token_type,
        }
    }
}

#[async_trait::async_trait]
impl OAuthProvider for GoogleOAuthService {
    type UserInfo = GoogleUserInfo;

    fn start_login(&self) -> AuthResult<OAuthStart> {
        let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
        let client = BasicClient::new(ClientId::new(self.client_id.clone()))
            .set_client_secret(ClientSecret::new(self.client_secret.clone()))
            .set_auth_uri(GOOGLE_AUTH_URL.clone())
            .set_token_uri(GOOGLE_OAUTH_TOKEN_URL.clone())
            .set_redirect_uri(self.redirect_uri.clone());

        let (authorization_url, csrf_state) = client
            .authorize_url(CsrfToken::new_random)
            .add_scopes(self.scopes.clone())
            .set_pkce_challenge(pkce_challenge)
            .url();

        Ok(OAuthStart {
            authorization_url: authorization_url.to_string(),
            csrf_state: csrf_state.secret().to_string(),
            pkce_verifier: pkce_verifier.secret().to_string(),
        })
    }

    fn start_login_with(&self, csrf_state: &str, pkce_verifier: &str) -> AuthResult<String> {
        let pkce_verifier = PkceCodeVerifier::new(pkce_verifier.to_string());
        let pkce_challenge = PkceCodeChallenge::from_code_verifier_sha256(&pkce_verifier);
        let client = BasicClient::new(ClientId::new(self.client_id.clone()))
            .set_client_secret(ClientSecret::new(self.client_secret.clone()))
            .set_auth_uri(GOOGLE_AUTH_URL.clone())
            .set_token_uri(GOOGLE_OAUTH_TOKEN_URL.clone())
            .set_redirect_uri(self.redirect_uri.clone());

        let (authorization_url, _csrf_state) = client
            .authorize_url(|| CsrfToken::new(csrf_state.to_string()))
            .add_scopes(self.scopes.clone())
            .set_pkce_challenge(pkce_challenge)
            .url();

        Ok(authorization_url.to_string())
    }

    async fn exchange_code(&self, code: &str, pkce_verifier: &str) -> AuthResult<TokenSet> {
        let resp = self
            .http
            .post(self.token_url.clone())
            .form(&[
                ("code", code),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("redirect_uri", self.redirect_uri.as_str()),
                ("grant_type", "authorization_code"),
                ("code_verifier", pkce_verifier),
            ])
            .send()
            .await
            .map_err(|_| OAuthServiceError::ExchangeFailed)?;

        if !resp.status().is_success() {
            tracing::warn!(status = %resp.status(), "Google OAuth code exchange failed");
            return Err(OAuthServiceError::ExchangeFailed.into());
        }

        let token = resp
            .json::<GoogleTokenResponse>()
            .await
            .map_err(|_| OAuthServiceError::ExchangeFailed)?;

        Ok(GoogleOAuthService::to_tokenset(token))
    }

    async fn refresh(&self, refresh_token: &str) -> AuthResult<TokenSet> {
        let resp = self
            .http
            .post(self.token_url.clone())
            .form(&[
                ("refresh_token", refresh_token),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|_| OAuthServiceError::RefreshFailed)?;

        if !resp.status().is_success() {
            tracing::warn!(status = %resp.status(), "Google OAuth token refresh failed");
            return Err(OAuthServiceError::RefreshFailed.into());
        }

        let token = resp
            .json::<GoogleTokenResponse>()
            .await
            .map_err(|_| OAuthServiceError::RefreshFailed)?;

        Ok(GoogleOAuthService::to_tokenset(token))
    }

    async fn fetch_userinfo(&self, access_token: &str) -> AuthResult<Self::UserInfo> {
        let resp = self
            .http
            .get(self.userinfo_url.clone())
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|_| OAuthServiceError::UserInfoFailed)?;

        if !resp.status().is_success() {
            tracing::warn!(status = %resp.status(), "Google OAuth userinfo request failed");
            return Err(OAuthServiceError::UserInfoFailed.into());
        }

        resp.json::<GoogleUserInfo>()
            .await
            .map_err(|_| OAuthServiceError::UserInfoFailed.into())
    }
}

impl std::fmt::Debug for GoogleTokenResponse {
    /// Holds the raw provider token response; no token field is rendered.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleTokenResponse")
            .field("access_token", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("scope", &self.scope)
            .field("token_type", &self.token_type)
            .field("id_token", &self.id_token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl std::fmt::Debug for GoogleOAuthService {
    /// Mirrors the redaction `GoogleOAuthConfig` already applies to
    /// `client_secret`, so the secret does not reappear on the service built
    /// from that config.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleOAuthService")
            .field("token_url", &self.token_url)
            .field("userinfo_url", &self.userinfo_url)
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .field("redirect_uri", &self.redirect_uri)
            .field("scopes", &self.scopes)
            .finish()
    }
}
