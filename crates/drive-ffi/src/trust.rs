//! Servers with a certificate they made themselves, such as on a home network. Nobody vouches for
//! those, so a person compares the fingerprint once with the one the server's installer printed.

use drive_core::ValidatedServerUrl;
use reqwest::tls::TlsInfo;
use sha2::{Digest, Sha256};

use crate::{bare_builder, http_builder, validate_server_url, DriveError};

/// A certificate that no public authority vouches for.
#[derive(Debug, Clone, uniffi::Record)]
pub struct UnknownCertificate {
    /// SHA-256 in groups of four, to compare with what the installer printed.
    pub fingerprint: String,
    /// Use this as the server address from now on if the person says it is right. It holds the
    /// certificate, and no other is accepted.
    pub trusted_address: String,
    /// The address already held another certificate, which the server no longer uses.
    pub changed: bool,
}

/// Ask before signing in, and never in the background: does the server have a certificate it made
/// itself, which nobody has trusted yet? `None` when the certificate is fine or not the problem.
/// Sends nothing about the person.
#[uniffi::export]
pub fn find_unknown_certificate(
    server_url: String,
) -> Result<Option<UnknownCertificate>, DriveError> {
    let server = validate_server_url(&server_url)?;
    let url = format!("{server}/healthz");
    if !server.base_url.starts_with("https://")
        || http_builder(&server).build()?.get(&url).send().is_ok()
    {
        return Ok(None);
    }

    let looking = bare_builder()
        .tls_danger_accept_invalid_certs(true)
        .tls_info(true)
        .build()?;
    let answer = looking.get(&url).send()?;
    let Some(certificate) = answer
        .extensions()
        .get::<TlsInfo>()
        .and_then(TlsInfo::peer_certificate)
    else {
        return Ok(None);
    };

    // Such as an expired one, which choosing it would not make valid.
    let changed = server.certificate.is_some();
    let chosen = ValidatedServerUrl {
        certificate: Some(certificate.to_vec()),
        ..server
    };
    http_builder(&chosen).build()?.get(&url).send()?;
    Ok(Some(UnknownCertificate {
        fingerprint: fingerprint(certificate),
        trusted_address: chosen.with_certificate(certificate),
        changed,
    }))
}

/// The address without the certificate it may hold, to show and to build links with.
#[uniffi::export]
pub fn shown_address(server_url: String) -> String {
    match server_url.split_once('#') {
        Some((address, _)) => address.to_string(),
        None => server_url,
    }
}

fn fingerprint(certificate: &[u8]) -> String {
    let hash = Sha256::digest(certificate);
    let groups: Vec<String> = hash
        .chunks(2)
        .map(|pair| format!("{:02x}{:02x}", pair[0], pair[1]))
        .collect();
    groups.join(" ")
}
