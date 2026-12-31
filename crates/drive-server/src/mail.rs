//! Sending invitations, and warnings about the server, through the admin's mail server, always encrypted on
//! the way there.

use std::time::Duration;

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm,
};
use lettre::{
    message::{header::ContentType, Mailbox},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use serde::{Deserialize, Serialize};

use crate::{
    error::AppError,
    routes::{fill_random, AppState},
    tables::Tables,
};

const KEY_CONTEXT: &str = "opsdesk-drive 2026-12-29 mail password v1";
const TIMEOUT: Duration = Duration::from_secs(20);

/// Everything but the password, which never leaves the server again.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub(crate) struct Settings {
    host: String,
    port: i32,
    security: String,
    username: String,
    sender: String,
    has_password: bool,
    /// Where warnings about the server go. Without it, to the sender's own address.
    warn_to: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct NewSettings {
    host: String,
    port: u16,
    security: String,
    #[serde(default)]
    username: String,
    /// Left out to keep the one that is there.
    password: Option<String>,
    sender: String,
    #[serde(default)]
    warn_to: Option<String>,
}

fn bad(what: &str) -> AppError {
    AppError::BadRequest(what.to_string())
}

/// From the server's own secret, which is not in its backups. After those are put back into another
/// server, the password has to be typed again.
fn key(state: &AppState) -> Aes256Gcm {
    Aes256Gcm::new(&blake3::derive_key(KEY_CONTEXT, state.api_token.as_bytes()).into())
}

fn seal(state: &AppState, password: &str) -> Vec<u8> {
    let mut nonce = [0u8; 12];
    fill_random(&mut nonce);
    let sealed = key(state).encrypt(&nonce.into(), password.as_bytes()).expect("it is short");
    [nonce.as_slice(), &sealed].concat()
}

fn open(state: &AppState, sealed: &[u8]) -> Option<String> {
    let (nonce, sealed) = sealed.split_first_chunk::<12>()?;
    String::from_utf8(key(state).decrypt(&(*nonce).into(), sealed).ok()?).ok()
}

pub(crate) async fn load(pool: &Tables) -> Result<Option<(Settings, Option<Vec<u8>>)>, sqlx::Error> {
    let settings: Option<Settings> = sqlx::query_as(
        r#"
        SELECT host, port, security, username, sender, sealed_password IS NOT NULL AS has_password, warn_to
        FROM mail_settings
        "#,
    )
    .fetch_optional(pool)
    .await?;
    let Some(settings) = settings else { return Ok(None) };
    let sealed = sqlx::query_scalar("SELECT sealed_password FROM mail_settings").fetch_one(pool).await?;
    Ok(Some((settings, sealed)))
}

pub(crate) async fn is_set_up(pool: &Tables) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM mail_settings)").fetch_one(pool).await
}

/// The address for warnings about the server. None without email set up.
pub(crate) async fn warnings_go_to(pool: &Tables) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT COALESCE(warn_to, sender) FROM mail_settings").fetch_optional(pool).await
}

pub(crate) async fn save(state: &AppState, new: NewSettings) -> Result<(), AppError> {
    let host = new.host.trim().to_ascii_lowercase();
    if host.is_empty()
        || host.len() > 253
        || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return Err(bad("the mail server needs a name such as smtp.example.com"));
    }
    if new.port == 0 || !["tls", "starttls"].contains(&new.security.as_str()) {
        return Err(bad("the port or the kind of encryption is not right"));
    }
    new.sender
        .parse::<Mailbox>()
        .map_err(|_| bad("the sender needs an address such as drive@example.com"))?;
    let warn_to = new.warn_to.as_deref().map(str::trim).filter(|address| !address.is_empty());
    if warn_to.is_some_and(|address| address.parse::<Mailbox>().is_err()) {
        return Err(bad("warnings need an address such as you@example.com"));
    }
    let password = new.password.as_deref().filter(|password| !password.is_empty());
    let mut tx = state.pool.begin().await?;
    // The password only stays for the server it was meant for.
    let kept: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT sealed_password FROM mail_settings WHERE host = $1 AND username = $2",
    )
    .bind(&host)
    .bind(new.username.trim())
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    let sealed = password.map(|password| seal(state, password)).or(kept);
    sqlx::query("DELETE FROM mail_settings").execute(&mut *tx).await?;
    sqlx::query(
        r#"
        INSERT INTO mail_settings (host, port, security, username, sealed_password, sender, warn_to)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
    )
    .bind(&host)
    .bind(i32::from(new.port))
    .bind(&new.security)
    .bind(new.username.trim())
    .bind(sealed)
    .bind(new.sender.trim())
    .bind(warn_to)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn send(
    state: &AppState,
    to: &str,
    subject: &str,
    text: String,
) -> Result<(), AppError> {
    let Some((settings, sealed)) = load(&state.pool).await? else {
        return Err(AppError::Conflict("set up the server's email first".to_string()));
    };
    let to: Mailbox = to.trim().parse().map_err(|_| bad("this is not an email address"))?;
    let sender: Mailbox =
        settings.sender.parse().map_err(|_| bad("the sender's address is not right"))?;
    let message = Message::builder()
        .from(sender)
        .to(to)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(text)
        .map_err(|_| bad("the message could not be written"))?;
    let said = |err: lettre::transport::smtp::Error| {
        tracing::warn!(error = %err, "an email was not sent");
        AppError::BadRequest(format!("the mail server did not take it: {}", explain(&err)))
    };
    let tls = TlsParameters::new(settings.host.clone()).map_err(said)?;
    let mut transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&settings.host)
        .port(u16::try_from(settings.port).unwrap_or_default())
        .timeout(Some(TIMEOUT))
        .tls(if settings.security == "tls" { Tls::Wrapper(tls) } else { Tls::Required(tls) });
    if !settings.username.is_empty() {
        let password = sealed.and_then(|sealed| open(state, &sealed)).ok_or_else(|| {
            AppError::Conflict("type the password of the mail server again".to_string())
        })?;
        transport = transport.credentials(Credentials::new(settings.username, password));
    }
    transport.build().send(message).await.map_err(said)?;
    Ok(())
}

/// The innermost reason, which says the most.
fn explain(err: &dyn std::error::Error) -> String {
    let mut reason = err;
    while let Some(source) = reason.source() {
        reason = source;
    }
    let reason = reason.to_string();
    if reason.contains("InvalidContentType") {
        return "the port and the kind of encryption do not fit together".to_string();
    }
    reason.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(token: &str) -> AppState {
        AppState {
            pool: sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://nobody@127.0.0.1:1/none")
                .unwrap()
                .into(),
            blobs: crate::BlobStore::new(std::env::temp_dir(), 1),
            api_token: token.to_string(),
        }
    }

    #[tokio::test]
    async fn only_this_server_can_open_the_password() {
        let sealed = seal(&state("one"), "secret of the mail server");
        assert!(!sealed.windows(6).any(|part| part == b"secret"));
        assert_eq!(open(&state("one"), &sealed).as_deref(), Some("secret of the mail server"));
        assert_eq!(open(&state("two"), &sealed), None);
        assert_eq!(open(&state("one"), b"short"), None);
    }
}
