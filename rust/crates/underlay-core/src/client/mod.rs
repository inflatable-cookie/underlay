//! Shared HTTP client for Underlay crates.
//!
//! Provides a pre-configured [`reqwest::Client`] with sensible defaults
//! (rustls TLS, JSON support, user-agent, connect/total timeouts) so that
//! consumers don't each configure their own.
//!
//! Two profiles:
//! - [`HttpClient::new`] - internal/trusted targets. Timeouts, normal
//!   redirects.
//! - [`HttpClient::external`] - untrusted/user-influenced targets. Adds SSRF
//!   guards: private/loopback/link-local hosts are rejected and redirects are
//!   constrained and re-checked at every hop.
//!
//! # Example
//!
//! ```rust
//! use underlay_core::client::HttpClient;
//!
//! let client = HttpClient::new();
//! let inner: &reqwest::Client = client.inner();
//! ```

use std::error::Error;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

pub use reqwest;

/// Default timeout for establishing a connection.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default overall request timeout (connect + transfer).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum redirect hops allowed for the external (SSRF-guarded) profile.
pub const EXTERNAL_MAX_REDIRECTS: usize = 3;

/// Error building or validating an HTTP client / URL.
///
/// Request URLs are removed from reqwest errors before they are wrapped here,
/// so formatting this error does not expose query strings.
#[derive(Debug, thiserror::Error)]
pub enum HttpClientError {
    #[error(transparent)]
    Build(reqwest::Error),
    #[error("blocked SSRF target: {0}")]
    BlockedTarget(String),
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
}

impl From<reqwest::Error> for HttpClientError {
    fn from(error: reqwest::Error) -> Self {
        Self::Build(error.without_url())
    }
}

/// Error reading a response with [`read_bounded_body`].
#[derive(Debug, thiserror::Error)]
pub enum ResponseBodyError {
    #[error("response body exceeds the {limit}-byte limit")]
    TooLarge { limit: usize },
    #[error(transparent)]
    Read(HttpClientError),
}

/// Return the response on success, or a URL-redacted error for a 4xx or 5xx.
///
/// Use on responses from [`ExternalRequestBuilder::send`] or
/// [`ExternalHttpClient::execute`] before reading a successful body.
pub fn redacted_error_for_status(
    response: reqwest::Response,
) -> Result<reqwest::Response, HttpClientError> {
    response.error_for_status().map_err(HttpClientError::from)
}

/// Collect a response body of at most `limit` bytes, including when its length is unknown.
///
/// Returns an error if the limit is exceeded and strips the URL from body read
/// errors. Call [`redacted_error_for_status`] first if error statuses should
/// be rejected.
pub async fn read_bounded_body(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ResponseBodyError> {
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(ResponseBodyError::TooLarge { limit });
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ResponseBodyError::Read(error.into()))?
    {
        if chunk.len() > limit - body.len() {
            return Err(ResponseBodyError::TooLarge { limit });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn safe_url_parse_reason(error: &reqwest::Error) -> &'static str {
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(parse_error) = cause.downcast_ref::<url::ParseError>() {
            return match parse_error {
                url::ParseError::RelativeUrlWithoutBase => "relative URL without a base",
                _ => "invalid URL",
            };
        }
        source = cause.source();
    }
    "could not parse URL"
}

/// A pre-configured HTTP client wrapping [`reqwest::Client`].
#[derive(Debug, Clone)]
pub struct HttpClient {
    inner: reqwest::Client,
}

impl HttpClient {
    /// Create a new HTTP client with default settings (timeouts + user-agent).
    ///
    /// # Panics
    ///
    /// Panics if reqwest cannot build even the timeout-only fallback client.
    /// Returning an unbounded client is not permitted.
    pub fn new() -> Self {
        Self::try_new().unwrap_or_else(bounded_fallback)
    }

    /// Try to create a new HTTP client with default settings.
    pub fn try_new() -> Result<Self, reqwest::Error> {
        base_builder(concat!("underlay/", env!("CARGO_PKG_VERSION")).to_string())
            .build()
            .map(|inner| Self { inner })
    }

    /// Create a new HTTP client with a custom user-agent.
    ///
    /// # Panics
    ///
    /// Panics if reqwest cannot build even the timeout-only fallback client.
    /// Returning an unbounded client is not permitted.
    pub fn with_user_agent(user_agent: impl Into<String>) -> Self {
        Self::try_with_user_agent(user_agent).unwrap_or_else(bounded_fallback)
    }

    /// Try to create a new HTTP client with a custom user-agent.
    pub fn try_with_user_agent(user_agent: impl Into<String>) -> Result<Self, reqwest::Error> {
        base_builder(user_agent.into())
            .build()
            .map(|inner| Self { inner })
    }

    /// Build a client for **untrusted / user-influenced** outbound targets.
    ///
    /// Returns [`ExternalHttpClient`], which enforces SSRF checks on every
    /// request and does not expose the raw [`reqwest::Client`] via `Deref` so
    /// callers cannot bypass IP-literal validation:
    /// - Validates every request URL's scheme (`http`/`https`) and rejects
    ///   private, loopback, link-local, and unspecified IP literals before any
    ///   network I/O.
    /// - Disables system/environment proxies (`.no_proxy()`) so `HTTP_PROXY` /
    ///   `HTTPS_PROXY` cannot bypass `ExternalDnsResolver`.
    /// - Installs a custom async DNS resolver that validates every resolved IP
    ///   at connect time (closing the DNS-rebinding TOCTOU window).
    /// - Caps redirects at [`EXTERNAL_MAX_REDIRECTS`] and rejects any hop that
    ///   targets a non-http(s) scheme or non-public IP literal with an error.
    pub fn external() -> Result<ExternalHttpClient, HttpClientError> {
        ExternalHttpClient::new()
    }

    /// Get a reference to the underlying [`reqwest::Client`].
    pub fn inner(&self) -> &reqwest::Client {
        &self.inner
    }

    /// Consume the wrapper and return the underlying [`reqwest::Client`].
    pub fn into_inner(self) -> reqwest::Client {
        self.inner
    }
}

/// An SSRF-guarded HTTP client for **untrusted / user-influenced** outbound
/// targets.
///
/// Unlike [`HttpClient`], this type intentionally does **not** implement
/// `Deref<Target = reqwest::Client>` and does not expose the inner
/// `reqwest::Client` (nor does [`ExternalRequestBuilder`] expose
/// `build_split`). `reqwest` skips custom DNS resolvers for IP-literal URLs,
/// so every request helper validates the target scheme and IP literal before
/// constructing or executing a request.
///
/// ```compile_fail
/// use underlay_core::client::HttpClient;
///
/// let client = HttpClient::external().unwrap();
/// // Must not deref to reqwest::Client:
/// let _raw: &underlay_core::client::reqwest::Client = &*client;
/// ```
///
/// ```compile_fail
/// use underlay_core::client::HttpClient;
///
/// let client = HttpClient::external().unwrap();
/// // Must not expose reqwest::RequestBuilder::build_split:
/// let (_raw_client, _req) = client.get("https://example.com").unwrap().build_split();
/// ```
#[derive(Debug, Clone)]
pub struct ExternalHttpClient {
    inner: reqwest::Client,
}

impl ExternalHttpClient {
    /// Build a new SSRF-guarded HTTP client.
    pub fn new() -> Result<Self, HttpClientError> {
        let inner = base_builder(concat!("underlay/", env!("CARGO_PKG_VERSION")).to_string())
            .no_proxy()
            .redirect(external_redirect_policy())
            .dns_resolver(Arc::new(ExternalDnsResolver))
            .build()?;
        Ok(Self { inner })
    }

    /// Start building an HTTP request after validating that the target URL
    /// uses `http`/`https` and is not a non-public IP literal.
    ///
    /// Domain names are validated asynchronously at connect time by
    /// `ExternalDnsResolver`.
    pub fn request(
        &self,
        method: reqwest::Method,
        url: impl reqwest::IntoUrl,
    ) -> Result<ExternalRequestBuilder, HttpClientError> {
        let parsed = url.into_url().map_err(|error| {
            HttpClientError::InvalidUrl(safe_url_parse_reason(&error).to_string())
        })?;
        validate_external_target(&parsed)?;
        Ok(ExternalRequestBuilder {
            inner: self.inner.request(method, parsed),
        })
    }

    /// Start building a `GET` request to a validated external target.
    pub fn get(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<ExternalRequestBuilder, HttpClientError> {
        self.request(reqwest::Method::GET, url)
    }

    /// Start building a `POST` request to a validated external target.
    pub fn post(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<ExternalRequestBuilder, HttpClientError> {
        self.request(reqwest::Method::POST, url)
    }

    /// Start building a `PUT` request to a validated external target.
    pub fn put(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<ExternalRequestBuilder, HttpClientError> {
        self.request(reqwest::Method::PUT, url)
    }

    /// Start building a `PATCH` request to a validated external target.
    pub fn patch(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<ExternalRequestBuilder, HttpClientError> {
        self.request(reqwest::Method::PATCH, url)
    }

    /// Start building a `DELETE` request to a validated external target.
    pub fn delete(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<ExternalRequestBuilder, HttpClientError> {
        self.request(reqwest::Method::DELETE, url)
    }

    /// Start building a `HEAD` request to a validated external target.
    pub fn head(
        &self,
        url: impl reqwest::IntoUrl,
    ) -> Result<ExternalRequestBuilder, HttpClientError> {
        self.request(reqwest::Method::HEAD, url)
    }

    /// Validate `request.url()` and execute the pre-built [`reqwest::Request`].
    /// See [`redacted_error_for_status`] and [`read_bounded_body`] for response handling.
    pub async fn execute(
        &self,
        request: reqwest::Request,
    ) -> Result<reqwest::Response, HttpClientError> {
        validate_external_target(request.url())?;
        self.inner
            .execute(request)
            .await
            .map_err(HttpClientError::from)
    }
}

/// Opaque request builder for [`ExternalHttpClient`].
///
/// Wraps [`reqwest::RequestBuilder`] without exposing `build_split` or the
/// underlying [`reqwest::Client`], so callers cannot extract a raw client to
/// bypass IP-literal SSRF validation. Its [`std::fmt::Debug`] implementation
/// intentionally omits the inner request, URL, and headers so credentials in
/// authorization headers or query strings cannot leak into logs.
pub struct ExternalRequestBuilder {
    inner: reqwest::RequestBuilder,
}

impl std::fmt::Debug for ExternalRequestBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalRequestBuilder")
            .finish_non_exhaustive()
    }
}

impl ExternalRequestBuilder {
    /// Add a single header to the request.
    pub fn header(self, key: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        Self {
            inner: self.inner.header(key.as_ref(), value.as_ref()),
        }
    }

    /// Add a set of headers to the request.
    pub fn headers(self, headers: reqwest::header::HeaderMap) -> Self {
        Self {
            inner: self.inner.headers(headers),
        }
    }

    /// Enable HTTP bearer authentication.
    pub fn bearer_auth(self, token: impl std::fmt::Display) -> Self {
        Self {
            inner: self.inner.bearer_auth(token),
        }
    }

    /// Enable HTTP basic authentication.
    pub fn basic_auth<U, P>(self, username: U, password: Option<P>) -> Self
    where
        U: std::fmt::Display,
        P: std::fmt::Display,
    {
        Self {
            inner: self.inner.basic_auth(username, password),
        }
    }

    /// Set the request body.
    pub fn body(self, body: impl Into<reqwest::Body>) -> Self {
        Self {
            inner: self.inner.body(body),
        }
    }

    /// Override the per-request timeout.
    pub fn timeout(self, timeout: Duration) -> Self {
        Self {
            inner: self.inner.timeout(timeout),
        }
    }

    /// Build the validated [`reqwest::Request`] without exposing the underlying
    /// [`reqwest::Client`].
    pub fn build(self) -> Result<reqwest::Request, HttpClientError> {
        let request = self.inner.build()?;
        validate_external_target(request.url())?;
        Ok(request)
    }

    /// Re-validate the target URL and send the request.
    /// See [`redacted_error_for_status`] and [`read_bounded_body`] for response handling.
    pub async fn send(self) -> Result<reqwest::Response, HttpClientError> {
        let (client, request) = self.inner.build_split();
        let request = request?;
        validate_external_target(request.url())?;
        client.execute(request).await.map_err(HttpClientError::from)
    }
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl std::ops::Deref for HttpClient {
    type Target = reqwest::Client;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

fn base_builder(user_agent: String) -> reqwest::ClientBuilder {
    bounded_builder().user_agent(user_agent)
}

fn bounded_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
        .timeout(DEFAULT_TIMEOUT)
}

fn bounded_fallback(build_error: reqwest::Error) -> HttpClient {
    tracing::warn!(
        %build_error,
        "configured HTTP client build failed; using timeout-bounded fallback without a user-agent"
    );

    let inner = bounded_builder().build().unwrap_or_else(|fallback_error| {
        panic!(
            "bounded HTTP client fallback failed after configured build error ({build_error}): {fallback_error}"
        )
    });

    HttpClient { inner }
}

/// Async DNS resolver for [`HttpClient::external`] that validates all resolved
/// addresses at connect time, avoiding blocking `ToSocketAddrs` calls on Tokio
/// worker threads and closing the DNS-rebinding TOCTOU window.
struct ExternalDnsResolver;

impl reqwest::dns::Resolve for ExternalDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str();
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, 0))
                .await
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> {
                    Box::new(HttpClientError::InvalidUrl(format!("{host}: {err}")))
                })?
                .collect();

            if addrs.is_empty() {
                return Err(Box::new(HttpClientError::InvalidUrl(format!(
                    "{host}: no addresses resolved"
                )))
                    as Box<dyn std::error::Error + Send + Sync>);
            }

            if addrs.iter().any(|addr| !is_public_ip(addr.ip())) {
                return Err(Box::new(HttpClientError::BlockedTarget(host.to_string()))
                    as Box<dyn std::error::Error + Send + Sync>);
            }

            let addrs: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

fn validate_external_target(url: &reqwest::Url) -> Result<(), HttpClientError> {
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(HttpClientError::InvalidUrl(format!(
                "unsupported scheme: {other}"
            )));
        }
    }

    let host = url
        .host()
        .ok_or_else(|| HttpClientError::InvalidUrl("URL must include a host".to_string()))?;

    match host {
        url::Host::Ipv4(v4) if !is_public_ip(IpAddr::V4(v4)) => {
            Err(HttpClientError::BlockedTarget(v4.to_string()))
        }
        url::Host::Ipv6(v6) if !is_public_ip(IpAddr::V6(v6)) => {
            Err(HttpClientError::BlockedTarget(v6.to_string()))
        }
        // Public IP literals are allowed; domain names are validated
        // asynchronously at connect time by `ExternalDnsResolver`.
        url::Host::Ipv4(_) | url::Host::Ipv6(_) | url::Host::Domain(_) => Ok(()),
    }
}

fn external_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        // The history includes the initial URL. Its length is the hop number
        // of the redirect being considered.
        if attempt.previous().len() > EXTERNAL_MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        match validate_external_target(attempt.url()) {
            Ok(()) => attempt.follow(),
            Err(err) => attempt.error(err),
        }
    })
}

/// Returns true if a URL's host resolves to (or is) a non-public address.
fn host_is_blocked(url: &reqwest::Url) -> Result<bool, HttpClientError> {
    let host = url
        .host()
        .ok_or_else(|| HttpClientError::InvalidUrl("URL must include a host".to_string()))?;

    match host {
        url::Host::Ipv4(v4) => Ok(!is_public_ip(IpAddr::V4(v4))),
        url::Host::Ipv6(v6) => Ok(!is_public_ip(IpAddr::V6(v6))),
        url::Host::Domain(domain) => {
            // Hostname: resolve every A/AAAA record and block if ANY is non-public
            // (defends against split-horizon / partial-rebind tricks).
            let port = url.port_or_known_default().unwrap_or(80);
            let addrs = (domain, port)
                .to_socket_addrs()
                .map_err(|e| HttpClientError::InvalidUrl(format!("{domain}: {e}")))?;

            let mut saw_any = false;
            for addr in addrs {
                saw_any = true;
                if !is_public_ip(addr.ip()) {
                    return Ok(true);
                }
            }

            if !saw_any {
                return Err(HttpClientError::InvalidUrl(format!(
                    "{domain}: no addresses resolved"
                )));
            }

            Ok(false)
        }
    }
}

/// Parse a URL and ensure it uses an `http` or `https` scheme.
fn parse_external_url(url: &str) -> Result<reqwest::Url, HttpClientError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|e| HttpClientError::InvalidUrl(e.to_string()))?;

    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        other => Err(HttpClientError::InvalidUrl(format!(
            "unsupported scheme: {other}"
        ))),
    }
}

/// Async version of [`host_is_blocked`] using [`tokio::net::lookup_host`].
async fn host_is_blocked_async(url: &reqwest::Url) -> Result<bool, HttpClientError> {
    let host = url
        .host()
        .ok_or_else(|| HttpClientError::InvalidUrl(url.to_string()))?;

    match host {
        url::Host::Ipv4(v4) => Ok(!is_public_ip(IpAddr::V4(v4))),
        url::Host::Ipv6(v6) => Ok(!is_public_ip(IpAddr::V6(v6))),
        url::Host::Domain(domain) => {
            let port = url.port_or_known_default().unwrap_or(80);
            let addrs = tokio::net::lookup_host((domain, port))
                .await
                .map_err(|e| HttpClientError::InvalidUrl(format!("{domain}: {e}")))?;

            let mut saw_any = false;
            for addr in addrs {
                saw_any = true;
                if !is_public_ip(addr.ip()) {
                    return Ok(true);
                }
            }

            if !saw_any {
                return Err(HttpClientError::InvalidUrl(format!(
                    "{domain}: no addresses resolved"
                )));
            }

            Ok(false)
        }
    }
}

/// Validate a URL for the external profile before sending (blocking).
///
/// Rejects non-http(s) schemes and any host that resolves to a private,
/// loopback, link-local, or unspecified address.
///
/// **Blocking:** resolves domain names synchronously via [`ToSocketAddrs`],
/// which blocks the calling thread. Async handlers should use
/// [`validate_external_url_async`] to avoid blocking Tokio worker threads.
pub fn validate_external_url(url: &str) -> Result<reqwest::Url, HttpClientError> {
    let parsed = parse_external_url(url)?;

    if host_is_blocked(&parsed)? {
        return Err(HttpClientError::BlockedTarget(
            parsed.host_str().unwrap_or(url).to_string(),
        ));
    }

    Ok(parsed)
}

/// Validate a URL for the external profile before sending without blocking
/// Tokio worker threads.
///
/// Rejects non-http(s) schemes and any host that resolves to a private,
/// loopback, link-local, or unspecified address using
/// [`tokio::net::lookup_host`].
pub async fn validate_external_url_async(url: &str) -> Result<reqwest::Url, HttpClientError> {
    let parsed = parse_external_url(url)?;

    if host_is_blocked_async(&parsed).await? {
        return Err(HttpClientError::BlockedTarget(
            parsed.host_str().unwrap_or(url).to_string(),
        ));
    }

    Ok(parsed)
}

/// Classify an IP address as publicly routable.
///
/// Blocks loopback, private (RFC 1918 / ULA), link-local (incl.
/// `169.254.0.0/16` metadata), unspecified, and other non-global ranges.
fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                // "This network" 0.0.0.0/8
                || octets[0] == 0
                // Reserved 240.0.0.0/4
                || octets[0] >= 240
                // Carrier-grade NAT 100.64.0.0/10
                || (octets[0] == 100 && (octets[1] & 0xC0) == 64)
                // Benchmarking 198.18.0.0/15
                || (octets[0] == 198 && (octets[1] & 0xFE) == 18))
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            let segments = v6.segments();
            let seg0 = segments[0];
            // Unique local fc00::/7
            if (seg0 & 0xFE00) == 0xFC00 {
                return false;
            }
            // Link-local fe80::/10
            if (seg0 & 0xFFC0) == 0xFE80 {
                return false;
            }
            // NAT64 well-known prefix 64:ff9b::/96
            if segments[0] == 0x0064
                && segments[1] == 0xFF9B
                && segments[2] == 0
                && segments[3] == 0
                && segments[4] == 0
                && segments[5] == 0
            {
                return false;
            }
            // Local-use NAT64 64:ff9b:1::/48 (RFC 8215)
            if segments[0] == 0x0064 && segments[1] == 0xFF9B && segments[2] == 0x0001 {
                return false;
            }
            // 6to4 2002::/16 (RFC 3056, embeds an IPv4 address)
            if seg0 == 0x2002 {
                return false;
            }
            // Teredo 2001::/32 (RFC 4380) and Documentation 2001:db8::/32 (RFC 3849)
            if seg0 == 0x2001 && (segments[1] == 0x0000 || segments[1] == 0x0DB8) {
                return false;
            }
            // IPv4-mapped ::ffff:0:0/96
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            // Deprecated IPv4-compatible ::/96
            segments[0..6] != [0, 0, 0, 0, 0, 0]
        }
    }
}

#[cfg(test)]
#[path = "tests/lib_tests.rs"]
mod tests;
