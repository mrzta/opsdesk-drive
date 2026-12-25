use std::{env, fmt, net::SocketAddr, path::PathBuf};

use thiserror::Error;

pub const DEFAULT_DATA_DIR: &str = "./data";
pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    MissingEnv(&'static str),

    #[error("invalid value for {var}: {message}")]
    InvalidEnv { var: &'static str, message: String },
}

/// Runtime configuration loaded from environment variables.
#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub data_dir: PathBuf,
    pub bind_addr: SocketAddr,
    pub api_token: Option<String>,
    pub max_blob_bytes: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"[REDACTED]")
            .field("data_dir", &self.data_dir)
            .field("bind_addr", &self.bind_addr)
            .field(
                "api_token",
                &self.api_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("max_blob_bytes", &self.max_blob_bytes)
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

        let api_token = lookup("API_TOKEN").filter(|v| !v.is_empty());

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

        Ok(Self {
            database_url,
            data_dir,
            bind_addr,
            api_token,
            max_blob_bytes,
        })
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
        let cfg = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(cfg.data_dir, PathBuf::from("./data"));
        assert_eq!(cfg.bind_addr, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(cfg.api_token, None);
        assert_eq!(cfg.max_blob_bytes, 2_097_152);

        map.insert("DATA_DIR", "/mnt/tank/drive".to_string());
        map.insert("BIND_ADDR", "0.0.0.0:9090".to_string());
        map.insert("API_TOKEN", "super-secret-token".to_string());
        map.insert("MAX_BLOB_BYTES", "4194304".to_string());

        let custom = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
        assert_eq!(custom.data_dir, PathBuf::from("/mnt/tank/drive"));
        assert_eq!(custom.bind_addr, "0.0.0.0:9090".parse().unwrap());
        assert_eq!(custom.api_token.as_deref(), Some("super-secret-token"));
        assert_eq!(custom.max_blob_bytes, 4_194_304);

        // Redacted Debug never exposes secrets.
        let dbg = format!("{custom:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(!dbg.contains("postgres://"));
    }
}
