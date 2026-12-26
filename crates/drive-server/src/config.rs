use std::{env, fmt, net::SocketAddr, path::PathBuf, str::FromStr};

use thiserror::Error;

pub const DEFAULT_DATA_DIR: &str = "./data";
pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
pub const DEFAULT_GC_INTERVAL_SECS: u64 = 3600; // 1 hour (0 disables GC)
/// 7 days: must outlast the slowest upload, since chunks are unreferenced until commit.
pub const DEFAULT_GC_GRACE_SECS: u64 = 7 * 24 * 60 * 60;
/// By default any account may use the whole server's disk, as before storage limits existed.
pub const DEFAULT_STORAGE_LIMIT_BYTES: u64 = 0;

/// Who may create an account on this server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RegistrationMode {
    /// Anyone may create the account, until one exists.
    #[default]
    Open,
    /// A valid, unused, unexpired invitation code is required.
    Invite,
    /// No new accounts may be created.
    Closed,
}

impl RegistrationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Invite => "invite",
            Self::Closed => "closed",
        }
    }
}

/// Older spelling kept as an alias for callers that use the brief's "sign-up mode" wording.
pub type SignupMode = RegistrationMode;

impl FromStr for RegistrationMode {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" | "public" => Ok(Self::Open),
            "invite" | "invitation" | "invite_only" | "invite-only" | "code" => Ok(Self::Invite),
            "closed" | "none" | "off" => Ok(Self::Closed),
            _ => Err("must be open, invite, or closed".to_string()),
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    MissingEnv(&'static str),

    #[error(
        "API_TOKEN is not set: refusing to start, because anyone who can reach the server could \
         delete files or replace the vault keys. Generate one with `openssl rand -hex 32` and use \
         the same value in your clients"
    )]
    MissingApiToken,

    #[error("invalid value for {var}: {message}")]
    InvalidEnv { var: &'static str, message: String },
}

/// Runtime configuration loaded from environment variables.
#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub data_dir: PathBuf,
    pub bind_addr: SocketAddr,
    pub api_token: String,
    pub max_blob_bytes: u64,
    pub gc_interval_secs: u64,
    pub gc_grace_secs: u64,
    /// Take the client's address from `X-Forwarded-For`, which only a reverse proxy may set.
    pub trust_proxy: bool,
    /// Refuse to create an account, e.g. on a server that is set up but not in use yet.
    pub registration_closed: bool,
    /// Open sign-up, invitation codes, or no sign-up at all.
    pub registration_mode: RegistrationMode,
    /// Maximum stored bytes on this server; zero means unlimited.
    pub storage_limit_bytes: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"[REDACTED]")
            .field("data_dir", &self.data_dir)
            .field("bind_addr", &self.bind_addr)
            .field("api_token", &"[REDACTED]")
            .field("max_blob_bytes", &self.max_blob_bytes)
            .field("gc_interval_secs", &self.gc_interval_secs)
            .field("gc_grace_secs", &self.gc_grace_secs)
            .field("trust_proxy", &self.trust_proxy)
            .field("registration_closed", &self.registration_closed)
            .field("registration_mode", &self.registration_mode)
            .field("storage_limit_bytes", &self.storage_limit_bytes)
            .finish()
    }
}

impl Config {
    /// Load configuration from process environment variables.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    pub(crate) fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let database_url = lookup("DATABASE_URL")
            .filter(|v| !v.trim().is_empty())
            .ok_or(ConfigError::MissingEnv("DATABASE_URL"))?;

        let data_dir = PathBuf::from(
            lookup("DATA_DIR")
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_DATA_DIR.to_string()),
        );

        let bind_raw = lookup("BIND_ADDR")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BIND_ADDR.to_string());
        let bind_addr: SocketAddr = bind_raw.parse().map_err(|e| ConfigError::InvalidEnv {
            var: "BIND_ADDR",
            message: format!("{e}"),
        })?;

        // Trimmed because clients cannot send surrounding whitespace in an HTTP header.
        let api_token = lookup("API_TOKEN")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .ok_or(ConfigError::MissingApiToken)?;

        let max_blob_bytes = match lookup("MAX_BLOB_BYTES").filter(|v| !v.trim().is_empty()) {
            Some(raw) => {
                let parsed: u64 = raw.parse().map_err(|e| ConfigError::InvalidEnv {
                    var: "MAX_BLOB_BYTES",
                    message: format!("{e}"),
                })?;
                if parsed == 0 {
                    return Err(ConfigError::InvalidEnv {
                        var: "MAX_BLOB_BYTES",
                        message: "must be greater than zero".to_string(),
                    });
                }
                parsed
            }
            None => DEFAULT_MAX_BLOB_BYTES,
        };

        let gc_interval_secs = parse_u64_env(&lookup, "GC_INTERVAL_SECS", DEFAULT_GC_INTERVAL_SECS)?;
        let gc_grace_secs = parse_u64_env(&lookup, "GC_GRACE_SECS", DEFAULT_GC_GRACE_SECS)?;

        let registration_closed = parse_bool_env(&lookup, "REGISTRATION_CLOSED")?;
        let registration_mode = match first_non_empty(&lookup, &["REGISTRATION_MODE", "SIGNUP_MODE", "SIGN_UP_MODE"]) {
            Some((var, raw)) => raw.parse().map_err(|message| ConfigError::InvalidEnv { var, message })?,
            None if registration_closed => RegistrationMode::Closed,
            None => RegistrationMode::Open,
        };
        let storage_limit_bytes = parse_storage_limit(&lookup)?;

        Ok(Self {
            database_url,
            data_dir,
            bind_addr,
            api_token,
            max_blob_bytes,
            gc_interval_secs,
            gc_grace_secs,
            trust_proxy: parse_bool_env(&lookup, "TRUST_PROXY")?,
            registration_closed: registration_mode == RegistrationMode::Closed,
            registration_mode,
            storage_limit_bytes,
        })
    }
}

fn parse_u64_env<F>(lookup: &F, var: &'static str, default: u64) -> Result<u64, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    match lookup(var).filter(|v| !v.trim().is_empty()) {
        Some(raw) => raw.parse::<u64>().map_err(|e| ConfigError::InvalidEnv {
            var,
            message: format!("{e}"),
        }),
        None => Ok(default),
    }
}

fn first_non_empty<F>(lookup: &F, vars: &[&'static str]) -> Option<(&'static str, String)>
where
    F: Fn(&str) -> Option<String>,
{
    vars.iter().find_map(|&var| {
        lookup(var)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(|value| (var, value))
    })
}

fn parse_storage_limit<F>(lookup: &F) -> Result<u64, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some((var, raw)) = first_non_empty(
        lookup,
        &[
            "STORAGE_LIMIT_BYTES",
            "ACCOUNT_STORAGE_LIMIT_BYTES",
            "DEFAULT_STORAGE_LIMIT_BYTES",
            "STORAGE_QUOTA_BYTES",
            "ACCOUNT_QUOTA_BYTES",
            "QUOTA_BYTES",
            "STORAGE_LIMIT",
        ],
    ) else {
        return Ok(DEFAULT_STORAGE_LIMIT_BYTES);
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "unlimited" | "none" | "off") {
        return Ok(0);
    }
    // Accept plain byte counts and the usual binary suffixes for operator convenience.
    let split = lower
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(lower.len());
    let (number, suffix) = lower.split_at(split);
    let multiplier: u64 = match suffix.trim() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => {
            return Err(ConfigError::InvalidEnv {
                var,
                message: "must be a byte count or 0/unlimited".to_string(),
            });
        }
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|value| value.checked_mul(multiplier))
        .ok_or_else(|| ConfigError::InvalidEnv {
            var,
            message: "must be a byte count or 0/unlimited".to_string(),
        })
}

fn parse_bool_env(
    lookup: impl Fn(&str) -> Option<String>,
    var: &'static str,
) -> Result<bool, ConfigError> {
    match lookup(var).unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "false" | "0" => Ok(false),
        "true" | "1" => Ok(true),
        _ => Err(ConfigError::InvalidEnv {
            var,
            message: "must be true or false".to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn config_loads_defaults_and_overrides() {
        let mut map = HashMap::new();
        assert!(matches!(
            Config::from_lookup(|k| map.get(k).cloned()),
            Err(ConfigError::MissingEnv("DATABASE_URL"))
        ));

        map.insert(
            "DATABASE_URL",
            "postgres://drive:drive@127.0.0.1:5432/opsdesk_drive".to_string(),
        );
        for blank in [None, Some(""), Some("  \n")] {
            if let Some(value) = blank {
                map.insert("API_TOKEN", value.to_string());
            }
            assert!(matches!(
                Config::from_lookup(|k| map.get(k).cloned()),
                Err(ConfigError::MissingApiToken)
            ));
        }

        map.insert("API_TOKEN", " super-secret-token\n".to_string());
        let cfg = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(cfg.data_dir, PathBuf::from("./data"));
        assert_eq!(cfg.bind_addr, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(cfg.api_token, "super-secret-token");
        assert_eq!(cfg.max_blob_bytes, 2_097_152);
        assert_eq!(cfg.gc_interval_secs, 3600);
        assert_eq!(cfg.gc_grace_secs, 604_800);
        assert_eq!(cfg.registration_mode, RegistrationMode::Open);
        assert_eq!(cfg.storage_limit_bytes, 0);

        map.insert("DATA_DIR", "/mnt/tank/drive".to_string());
        map.insert("BIND_ADDR", "0.0.0.0:9090".to_string());
        map.insert("MAX_BLOB_BYTES", "4194304".to_string());
        map.insert("GC_INTERVAL_SECS", "0".to_string());
        map.insert("GC_GRACE_SECS", "1800".to_string());
        map.insert("TRUST_PROXY", "true".to_string());
        map.insert("REGISTRATION_MODE", "invite".to_string());
        map.insert("STORAGE_LIMIT_BYTES", "10 MiB".to_string());

        let custom = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(custom.data_dir, PathBuf::from("/mnt/tank/drive"));
        assert_eq!(custom.bind_addr, "0.0.0.0:9090".parse().unwrap());
        assert_eq!(custom.max_blob_bytes, 4_194_304);
        assert_eq!(custom.gc_interval_secs, 0);
        assert_eq!(custom.gc_grace_secs, 1800);
        assert!(custom.trust_proxy && !cfg.trust_proxy);
        assert_eq!(custom.registration_mode, RegistrationMode::Invite);
        assert_eq!(custom.storage_limit_bytes, 10 * 1024 * 1024);

        let dbg = format!("{custom:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(!dbg.contains("postgres://"));

        // The legacy switch still closes sign-up, while explicit "open" wins over it.
        map.remove("STORAGE_LIMIT_BYTES");
        map.remove("REGISTRATION_MODE");
        map.insert("REGISTRATION_CLOSED", "true".to_string());
        let closed = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(closed.registration_mode, RegistrationMode::Closed);
        assert!(closed.registration_closed);
        map.insert("SIGNUP_MODE", "open".to_string());
        let reopened = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(reopened.registration_mode, RegistrationMode::Open);
        map.insert("SIGNUP_MODE", "sometimes".to_string());
        assert!(matches!(
            Config::from_lookup(|k| map.get(k).cloned()),
            Err(ConfigError::InvalidEnv { var: "SIGNUP_MODE", .. })
        ));
    }
}
