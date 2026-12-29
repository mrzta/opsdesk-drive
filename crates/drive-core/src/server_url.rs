//! Server address policy shared by the FFI, the sync folder, the command line and the apps.
//!
//! Vaults are end-to-end encrypted, but a plain `http://` server still exposes session tokens to
//! anyone on the network. Everything that leaves this computer therefore goes over HTTPS, home
//! networks included. Plain HTTP is accepted only on loopback, for development. Addresses are parsed with a real
//! URL parser so user info, IPv6 literals, odd IPv4 spellings and look-alike host names cannot
//! bypass the check.
//!
//! A server may have a certificate it made itself. Once a person has compared its fingerprint, the
//! certificate is kept behind the address, as `https://host:9443#cert=<base64url>`, and is then the
//! only one accepted for that server.

use std::fmt;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

use url::{Host, Url};

/// How the client reaches a validated server address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerUrlKind {
    /// HTTPS from any host.
    Https,
    /// Plain HTTP to loopback (`localhost`, `127.0.0.0/8`, `::1`).
    InsecureLocalhost,
}

impl ServerUrlKind {
    /// True when the connection is not encrypted in transit.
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
    /// The only certificate (DER) to accept, for a server that made its own.
    pub certificate: Option<Vec<u8>>,
}

impl ValidatedServerUrl {
    /// The address to remember, which includes the certificate.
    pub fn with_certificate(&self, certificate: &[u8]) -> String {
        format!("{}#{CERTIFICATE}{}", self.base_url, URL_SAFE_NO_PAD.encode(certificate))
    }
}

/// The address without the certificate, to show and to build links with.
impl fmt::Display for ValidatedServerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.base_url)
    }
}

const CERTIFICATE: &str = "cert=";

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
                "the server address must be a valid https:// address: {detail}"
            ),
            Self::InsecureHttp { host } => write!(
                f,
                "the connection to {host} would not be encrypted; use its https:// address"
            ),
        }
    }
}

impl std::error::Error for ServerUrlError {}

/// Parse and validate a server base URL, refusing plain HTTP to any other computer.
pub fn validate_server_url(server_url: &str) -> Result<ValidatedServerUrl, ServerUrlError> {
    let trimmed = server_url.trim();
    if trimmed.is_empty() {
        return Err(ServerUrlError::Invalid(
            "the server address is empty".to_string(),
        ));
    }

    let mut url = Url::parse(trimmed).map_err(|err| ServerUrlError::Invalid(err.to_string()))?;
    let scheme = url.scheme().to_string();
    if scheme != "http" && scheme != "https" {
        return Err(ServerUrlError::Invalid(format!(
            "unsupported scheme '{scheme}'"
        )));
    }
    let certificate = match url.fragment() {
        None => None,
        Some(fragment) => Some(
            fragment
                .strip_prefix(CERTIFICATE)
                .and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
                .filter(|certificate| !certificate.is_empty() && scheme == "https")
                .ok_or_else(|| {
                    ServerUrlError::Invalid("the part after # is not a certificate".to_string())
                })?,
        ),
    };
    if url.query().is_some() {
        return Err(ServerUrlError::Invalid(
            "the server address must not include a query".to_string(),
        ));
    }

    let host = url
        .host()
        .ok_or_else(|| ServerUrlError::Invalid("the server address has no host".to_string()))?;
    let kind = if scheme == "https" {
        ServerUrlKind::Https
    } else if is_loopback(&host) {
        ServerUrlKind::InsecureLocalhost
    } else {
        return Err(ServerUrlError::InsecureHttp {
            host: url.host_str().unwrap_or("that host").to_string(),
        });
    };

    url.set_fragment(None);
    let base_url = url.as_str().trim_end_matches('/').to_string();
    Ok(ValidatedServerUrl {
        base_url,
        kind,
        certificate,
    })
}

fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => {
            // A single trailing dot is the same DNS name as the bare name. Anything else (such as
            // localhost.example.com or localhost.localdomain) is not necessarily loopback.
            let domain: &str = domain;
            let name = domain.strip_suffix('.').unwrap_or(domain);
            name.eq_ignore_ascii_case("localhost")
        }
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|mapped| mapped.is_loopback())
        }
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
    fn a_certificate_is_kept_behind_the_address() {
        let plain = validate_server_url("https://192.168.1.20:9443/").unwrap();
        assert_eq!(plain.certificate, None);
        let kept = plain.with_certificate(b"certificate");
        let again = validate_server_url(&kept).unwrap();
        assert_eq!(again.certificate.as_deref(), Some(&b"certificate"[..]));
        assert_eq!(again.base_url, "https://192.168.1.20:9443");
        assert_eq!(again.to_string(), plain.base_url);
        invalid("https://drive.example.com#cert=");
        invalid("https://drive.example.com#cert=!!");
        invalid("https://drive.example.com#other");
        invalid("http://localhost:8080#cert=Y2VydA");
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
    fn http_to_other_computers_on_the_same_network_is_refused() {
        for url in [
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://192.168.1.25:8080/",
            "http://169.254.1.1/",
            "http://100.64.0.1/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:192.168.1.5]/",
        ] {
            refused(url);
        }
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
