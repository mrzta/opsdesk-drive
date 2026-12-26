//! Server address policy shared by the FFI, the sync folder and the apps.
//!
//! Vaults are end-to-end encrypted, but a plain `http://` server still exposes session tokens to
//! anyone on the network. Plain HTTP is therefore accepted only on loopback and private networks,
//! where the traffic never leaves a trusted network boundary. Addresses are parsed with a real
//! URL parser so user info, IPv6 literals, odd IPv4 spellings and look-alike host names cannot
//! bypass the check.

use std::{fmt, net::Ipv4Addr, net::Ipv6Addr};

use url::{Host, Url};

/// How the client reaches a validated server address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerUrlKind {
    /// HTTPS from any host.
    Https,
    /// Plain HTTP to loopback (`localhost`, `127.0.0.0/8`, `::1`).
    InsecureLocalhost,
    /// Plain HTTP to a private, link-local or shared network address.
    InsecurePrivateNetwork,
}

impl ServerUrlKind {
    /// True when the connection is not encrypted in transit and must be warned about.
    pub fn is_insecure_http(self) -> bool {
        !matches!(self, Self::Https)
    }
}

/// A server address that passed the transport policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedServerUrl {
    /// Trimmed, normalized base URL without a trailing slash.
    pub base_url: String,
    pub kind: ServerUrlKind,
}

/// Why a server address was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerUrlError {
    Invalid(String),
    InsecureHttp { host: String },
}

impl fmt::Display for ServerUrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(detail) => write!(
                f,
                "server_url must be a valid https:// address (or http:// for localhost or a private network server): {detail}"
            ),
            Self::InsecureHttp { host } => write!(
                f,
                "server_url uses plain http:// for {host}; use https:// except for localhost or a private network server"
            ),
        }
    }
}

impl std::error::Error for ServerUrlError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostScope {
    Localhost,
    PrivateNetwork,
}

/// Parse and validate a server base URL, refusing plain HTTP to public hosts.
pub fn validate_server_url(server_url: &str) -> Result<ValidatedServerUrl, ServerUrlError> {
    let trimmed = server_url.trim();
    if trimmed.is_empty() {
        return Err(ServerUrlError::Invalid(
            "the server address is empty".to_string(),
        ));
    }

    let url = Url::parse(trimmed).map_err(|err| ServerUrlError::Invalid(err.to_string()))?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(ServerUrlError::Invalid(format!(
            "unsupported scheme '{scheme}'"
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ServerUrlError::Invalid(
            "the server address must not include a query or fragment".to_string(),
        ));
    }

    let host = url
        .host()
        .ok_or_else(|| ServerUrlError::Invalid("the server address has no host".to_string()))?;
    let scope = classify_host(&host);

    let kind = if scheme == "https" {
        ServerUrlKind::Https
    } else {
        match scope {
            Some(HostScope::Localhost) => ServerUrlKind::InsecureLocalhost,
            Some(HostScope::PrivateNetwork) => ServerUrlKind::InsecurePrivateNetwork,
            None => {
                return Err(ServerUrlError::InsecureHttp {
                    host: url.host_str().unwrap_or("that host").to_string(),
                });
            }
        }
    };

    let base_url = url.as_str().trim_end_matches('/').to_string();
    Ok(ValidatedServerUrl { base_url, kind })
}

fn classify_host(host: &Host<&str>) -> Option<HostScope> {
    match host {
        Host::Domain(domain) => {
            // A single trailing dot is the same DNS name as the bare name. Anything else (such as
            // localhost.example.com or localhost.localdomain) is not necessarily loopback.
            let domain: &str = domain;
            let name = domain.strip_suffix('.').unwrap_or(domain);
            name.eq_ignore_ascii_case("localhost")
                .then_some(HostScope::Localhost)
        }
        Host::Ipv4(ip) => classify_ipv4(*ip),
        Host::Ipv6(ip) => classify_ipv6(*ip),
    }
}

fn classify_ipv4(ip: Ipv4Addr) -> Option<HostScope> {
    if ip.is_loopback() {
        return Some(HostScope::Localhost);
    }
    let octets = ip.octets();
    let shared_carrier_grade_nat = octets[0] == 100 && (octets[1] & 0xc0) == 64;
    if ip.is_private() || ip.is_link_local() || shared_carrier_grade_nat {
        Some(HostScope::PrivateNetwork)
    } else {
        None
    }
}

fn classify_ipv6(ip: Ipv6Addr) -> Option<HostScope> {
    if ip.is_loopback() {
        return Some(HostScope::Localhost);
    }
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return classify_ipv4(mapped);
    }
    let first = ip.segments()[0];
    let unique_local = (first & 0xfe00) == 0xfc00; // fc00::/7
    let link_local = (first & 0xffc0) == 0xfe80; // fe80::/10
    if unique_local || link_local {
        Some(HostScope::PrivateNetwork)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn https(url: &str, expected: &str) {
        let validated = validate_server_url(url).unwrap();
        assert_eq!(validated.base_url, expected);
        assert_eq!(validated.kind, ServerUrlKind::Https);
        assert!(!validated.kind.is_insecure_http());
    }

    fn insecure(url: &str, expected_kind: ServerUrlKind, expected_base: &str) {
        let validated = validate_server_url(url).unwrap();
        assert_eq!(validated.base_url, expected_base);
        assert_eq!(validated.kind, expected_kind);
        assert!(validated.kind.is_insecure_http());
    }

    fn insecure_kind(url: &str, expected_kind: ServerUrlKind) {
        let validated = validate_server_url(url).unwrap();
        assert_eq!(validated.kind, expected_kind);
        assert!(validated.kind.is_insecure_http());
    }

    fn refused(url: &str) {
        assert!(
            matches!(
                validate_server_url(url),
                Err(ServerUrlError::InsecureHttp { .. })
            ),
            "{url} should have been refused as insecure plain HTTP, got {:?}",
            validate_server_url(url)
        );
    }

    fn invalid(url: &str) {
        assert!(
            matches!(validate_server_url(url), Err(ServerUrlError::Invalid(_))),
            "{url} should have been refused as invalid, got {:?}",
            validate_server_url(url)
        );
    }

    fn rejected(url: &str) {
        assert!(
            validate_server_url(url).is_err(),
            "{url} should have been refused, got {:?}",
            validate_server_url(url)
        );
    }

    #[test]
    fn https_is_allowed_everywhere_and_normalized() {
        https("https://drive.example.com", "https://drive.example.com");
        https("https://drive.example.com/", "https://drive.example.com");
        https(
            "  HTTPS://Drive.Example.com/base/  ",
            "https://drive.example.com/base",
        );
        https("https://drive.example.com:443", "https://drive.example.com");
        https("https://drive.example.com:8443/", "https://drive.example.com:8443");
        https("https://8.8.8.8/", "https://8.8.8.8");
        https("https://[2001:4860:4860::8888]/", "https://[2001:4860:4860::8888]");
        https("https://localhost:8443", "https://localhost:8443");
        https("https://192.168.1.10/", "https://192.168.1.10");
        https("https://user:pass@drive.example.com/", "https://user:pass@drive.example.com");
    }

    #[test]
    fn http_to_localhost_and_loopback_is_allowed() {
        let local = ServerUrlKind::InsecureLocalhost;
        insecure("http://localhost", local, "http://localhost");
        insecure("http://LOCALHOST:8080/", local, "http://localhost:8080");
        insecure_kind("http://localhost./", local);
        insecure("http://127.0.0.1:8080/", local, "http://127.0.0.1:8080");
        insecure("http://127.1/", local, "http://127.0.0.1");
        insecure("http://127.255.255.254/", local, "http://127.255.255.254");
        insecure("http://[::1]:8080/", local, "http://[::1]:8080");
        insecure_kind("http://[::ffff:127.0.0.1]/", local);
        // The actual host after user info is still localhost, so this connects locally.
        insecure(
            "http://example.com@localhost:8080/",
            local,
            "http://example.com@localhost:8080",
        );
    }

    #[test]
    fn http_to_private_and_link_local_networks_is_allowed() {
        let private = ServerUrlKind::InsecurePrivateNetwork;
        for (url, expected) in [
            ("http://10.0.0.1/", "http://10.0.0.1"),
            ("http://10.255.255.255:8080/", "http://10.255.255.255:8080"),
            ("http://172.16.0.1/", "http://172.16.0.1"),
            ("http://172.31.255.255/", "http://172.31.255.255"),
            ("http://192.168.0.1/", "http://192.168.0.1"),
            ("http://192.168.1.25:8080/", "http://192.168.1.25:8080"),
            ("http://169.254.1.1/", "http://169.254.1.1"),
            ("http://100.64.0.1/", "http://100.64.0.1"),
            ("http://100.127.255.254/", "http://100.127.255.254"),
            ("http://[fc00::1]/", "http://[fc00::1]"),
            ("http://[fd12:3456:789a::1]:8080/", "http://[fd12:3456:789a::1]:8080"),
            ("http://[fe80::1]/", "http://[fe80::1]"),
        ] {
            insecure(url, private, expected);
        }
        insecure_kind("http://[::ffff:192.168.1.5]/", private);
    }

    #[test]
    fn http_to_public_hosts_is_refused() {
        for url in [
            "http://drive.example.com",
            "http://drive.example.com:8080/",
            "http://8.8.8.8/",
            "http://1.1.1.1/",
            "http://11.0.0.1/",
            "http://172.15.255.255/",
            "http://172.32.0.1/",
            "http://192.169.0.1/",
            "http://100.63.255.255/",
            "http://100.128.0.1/",
            "http://169.253.0.1/",
            "http://0.0.0.0/",
            "http://255.255.255.255/",
            "http://[::]/",
            "http://[2001:4860:4860::8888]/",
            "http://[2001:db8::1]/",
            "http://[::ffff:8.8.8.8]/",
        ] {
            refused(url);
        }
    }

    #[test]
    fn look_alikes_and_user_info_cannot_disguise_public_hosts() {
        for url in [
            "http://localhost.example.com/",
            "http://localhost.evil.com/",
            "http://notlocalhost/",
            "http://localhost-local/",
            "http://examplelocalhost/",
            "http://127.0.0.1.example.com/",
            "http://192.168.1.1.example.com/",
            "http://localhost@example.com/",
            "http://127.0.0.1@example.com/",
            "http://user:pass@example.com/",
            "http://example.com/?host=localhost",
            "http://example.com/#localhost",
            "http://localhost%2eevil.com/",
            "http://local\u{043e}st/", // Cyrillic o is not ASCII localhost
            "http://evil.com\\@localhost/",
        ] {
            rejected(url);
        }
    }

    #[test]
    fn malformed_and_non_http_addresses_are_invalid() {
        for url in [
            "",
            "   ",
            "localhost:8080",
            "drive.example.com",
            "ftp://localhost/",
            "file:///etc/passwd",
            "ws://localhost/",
            "http://",
            "https://",
            "http:///",
            "http://exa mple.com/",
            "http://localhost:99999/",
            "http://localhost:abc/",
            "http://[::1/",
            "http://localhost/?x=1",
            "http://localhost/#x",
            "https://example.com/?x=1",
            "https://example.com/#x",
        ] {
            invalid(url);
        }
    }
}
