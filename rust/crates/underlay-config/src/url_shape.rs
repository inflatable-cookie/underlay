//! The little URL parsing the validators and the origin rewrite need.
//!
//! Deliberately strict: anything ambiguous (userinfo, backslashes, whitespace,
//! odd ports) is not a URL, so a validator never guesses a host.

use std::net::IpAddr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WebUrl {
    pub(crate) scheme: &'static str,
    /// Lower case; IPv6 keeps its brackets.
    pub(crate) host: String,
    /// `None` when absent or the scheme default.
    pub(crate) port: Option<u16>,
    /// Everything after the authority: path, query and fragment.
    pub(crate) rest: String,
}

impl WebUrl {
    /// Parse an absolute `http`/`https` URL.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        if value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        {
            return None;
        }
        let (scheme, after) = value.split_once("://")?;
        let scheme = if scheme.eq_ignore_ascii_case("https") {
            "https"
        } else if scheme.eq_ignore_ascii_case("http") {
            "http"
        } else {
            return None;
        };
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (authority, rest) = after.split_at(end);
        if authority.contains('@') {
            return None;
        }
        let (host, port) = split_host_port(authority)?;
        let default_port = if scheme == "https" { 443 } else { 80 };
        Some(Self {
            scheme,
            host,
            port: port.filter(|port| *port != default_port),
            rest: rest.to_owned(),
        })
    }

    /// Parse a bare origin: no path other than an optional trailing slash.
    pub(crate) fn parse_origin(value: &str) -> Option<Self> {
        Self::parse(value).filter(|url| url.rest.is_empty() || url.rest == "/")
    }

    pub(crate) fn origin(&self) -> String {
        match self.port {
            Some(port) => format!("{}://{}:{port}", self.scheme, self.host),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }
}

fn split_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (address, after) = inner.split_once(']')?;
        address.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':')?),
        };
        (format!("[{address}]"), port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        if !is_host_name(host) {
            return None;
        }
        (host.to_owned(), port)
    };
    let port = match port {
        Some(port) => Some(port.parse::<u16>().ok().filter(|port| *port != 0)?),
        None => None,
    };
    Some((host.to_ascii_lowercase(), port))
}

/// A DNS name or IPv4 literal.
pub(crate) fn is_host_name(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('.')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// `localhost`, `*.localhost`, or a loopback or unspecified address.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if host.starts_with("127.") && host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return true;
    }
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|ip| ip.is_loopback() || ip.is_unspecified())
        }
        Err(_) => false,
    }
}

/// A host that only resolves on a developer machine.
pub(crate) fn is_local_host(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    is_loopback_host(&host) || host == "test" || host.ends_with(".test")
}
