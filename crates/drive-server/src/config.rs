use std::{env, fmt, net::SocketAddr, path::PathBuf};

use thiserror::Error;

pub const DEFAULT_DATA_DIR: &str = "./data";
pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
pub const DEFAULT_GC_INTERVAL_SECS: u64 = 3600; // 1 hour (0 disables GC)
/// 7 days: must outlast the slowest upload, since chunks are unreferenced until commit.
pub const DEFAULT_GC_GRACE_SECS: u64 = 7 * 24 * 60 * 60;
/// How long someone has to finish sending a file to a file request.
pub const DEFAULT_UNFINISHED_UPLOAD_HOURS: u32 = 48;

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

/// Days that a backup is kept.
pub const DEFAULT_BACKUP_KEEP_DAYS: u64 = 30;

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
    pub unfinished_upload_hours: u32,
    /// Take the client's address from `X-Forwarded-For`, which only a reverse proxy may set.
    pub trust_proxy: bool,
    /// Where a copy of everything goes once a day. None without it.
    pub backup_dir: Option<PathBuf>,
    pub backup_keep_days: u32,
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
            .field("unfinished_upload_hours", &self.unfinished_upload_hours)
            .field("trust_proxy", &self.trust_proxy)
            .field("backup_dir", &self.backup_dir)
            .field("backup_keep_days", &self.backup_keep_days)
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
        let unfinished_upload_hours = u32::try_from(parse_u64_env(
            &lookup,
            "UNFINISHED_UPLOAD_HOURS",
            DEFAULT_UNFINISHED_UPLOAD_HOURS.into(),
        )?)
        .ok()
        .filter(|hours| *hours > 0)
        .ok_or_else(|| ConfigError::InvalidEnv {
            var: "UNFINISHED_UPLOAD_HOURS",
            message: "must be a number of hours, at least 1".to_string(),
        })?;
        let gc_grace_secs = parse_u64_env(&lookup, "GC_GRACE_SECS", DEFAULT_GC_GRACE_SECS)?;

        Ok(Self {
            database_url,
            data_dir,
            bind_addr,
            api_token,
            max_blob_bytes,
            gc_interval_secs,
            gc_grace_secs,
            unfinished_upload_hours,
            trust_proxy: parse_bool_env(&lookup, "TRUST_PROXY")?,
            backup_dir: lookup("BACKUP_DIR").filter(|v| !v.trim().is_empty()).map(PathBuf::from),
            backup_keep_days: u32::try_from(parse_u64_env(
                &lookup,
                "BACKUP_KEEP_DAYS",
                DEFAULT_BACKUP_KEEP_DAYS,
            )?)
            .ok()
            .filter(|days| (1..=3650).contains(days))
            .ok_or_else(|| ConfigError::InvalidEnv {
                var: "BACKUP_KEEP_DAYS",
                message: "must be a number of days from 1 to 3650".to_string(),
            })?,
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

        map.insert("DATA_DIR", "/mnt/tank/drive".to_string());
        map.insert("BIND_ADDR", "0.0.0.0:9090".to_string());
        map.insert("MAX_BLOB_BYTES", "4194304".to_string());
        map.insert("GC_INTERVAL_SECS", "0".to_string());
        map.insert("GC_GRACE_SECS", "1800".to_string());
        map.insert("TRUST_PROXY", "true".to_string());

        let custom = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(custom.data_dir, PathBuf::from("/mnt/tank/drive"));
        assert_eq!(custom.bind_addr, "0.0.0.0:9090".parse().unwrap());
        assert_eq!(custom.max_blob_bytes, 4_194_304);
        assert_eq!(custom.gc_interval_secs, 0);
        assert_eq!(custom.gc_grace_secs, 1800);
        assert!(custom.trust_proxy && !cfg.trust_proxy);

        let dbg = format!("{custom:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(!dbg.contains("postgres://"));
    }
}
