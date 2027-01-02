use std::{env, fmt, net::SocketAddr, path::PathBuf};

use thiserror::Error;

use crate::s3::S3Settings;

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
    pub trust_proxy: usize,
    /// Where a copy of everything goes once a day. None without it.
    pub backup_dir: Option<PathBuf>,
    /// Or this bucket, which is another one than that of the pieces.
    pub backup_s3: Option<S3Settings>,
    pub backup_keep_days: u32,
    /// Whether people can open their drive in a browser. Off unless the admin wants it, as the page comes from this
    /// server each time, and whoever breaks in here could change it.
    pub web_interface: bool,
    /// Where the encrypted pieces go instead of the data folder, see [`crate::store`].
    pub s3: Option<S3Settings>,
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
            .field("backup_s3", &self.backup_s3)
            .field("backup_keep_days", &self.backup_keep_days)
            .field("web_interface", &self.web_interface)
            .field("s3", &self.s3)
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
        let backup_dir = lookup("BACKUP_DIR").filter(|v| !v.trim().is_empty()).map(PathBuf::from);
        let (s3, backup_s3) = (s3_settings(&lookup, &PIECES)?, s3_settings(&lookup, &BACKUPS)?);
        let no_backup_there = |why: &str| ConfigError::InvalidEnv { var: "BACKUP_S3_BUCKET", message: why.to_string() };
        if backup_dir.is_some() && backup_s3.is_some() {
            return Err(no_backup_there("BACKUP_DIR is set too. Backups go to one of the two"));
        }
        let place = |s3: &S3Settings| (s3.endpoint.trim_end_matches('/').to_lowercase(), s3.bucket.clone());
        if s3.as_ref().zip(backup_s3.as_ref()).is_some_and(|(a, b)| place(a) == place(b)) {
            return Err(no_backup_there("is the bucket with the files. A backup there would be gone together with them"));
        }

        Ok(Self {
            database_url,
            data_dir,
            bind_addr,
            api_token,
            max_blob_bytes,
            gc_interval_secs,
            gc_grace_secs,
            unfinished_upload_hours,
            trust_proxy: parse_proxies(&lookup, "TRUST_PROXY")?,
            web_interface: match lookup("WEB_INTERFACE").as_deref().map(str::trim) {
                None | Some("" | "off") => false,
                Some("on") => true,
                Some(_) => {
                    let message = "must be on or off".to_string();
                    return Err(ConfigError::InvalidEnv { var: "WEB_INTERFACE", message });
                }
            },
            backup_dir,
            backup_s3,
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
            s3,
        })
    }
}

/// How the settings of a bucket are called.
struct S3Names {
    endpoint: &'static str,
    bucket: &'static str,
    region: &'static str,
    access_key: &'static str,
    secret_key: &'static str,
    limit_gb: Option<&'static str>,
}

const PIECES: S3Names = S3Names {
    endpoint: "S3_ENDPOINT",
    bucket: "S3_BUCKET",
    region: "S3_REGION",
    access_key: "S3_ACCESS_KEY",
    secret_key: "S3_SECRET_KEY",
    limit_gb: Some("S3_LIMIT_GB"),
};

const BACKUPS: S3Names = S3Names {
    endpoint: "BACKUP_S3_ENDPOINT",
    bucket: "BACKUP_S3_BUCKET",
    region: "BACKUP_S3_REGION",
    access_key: "BACKUP_S3_ACCESS_KEY",
    secret_key: "BACKUP_S3_SECRET_KEY",
    limit_gb: None,
};

/// None without a bucket. The others have to be there with it.
fn s3_settings<F>(lookup: &F, names: &S3Names) -> Result<Option<S3Settings>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let value = |var| lookup(var).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
    let needed = |var| value(var).ok_or(ConfigError::MissingEnv(var));
    let invalid = |var, message: &str| Err(ConfigError::InvalidEnv { var, message: message.to_string() });
    let Some(bucket) = value(names.bucket) else { return Ok(None) };
    if !bucket.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte)) || bucket.contains("..") {
        return invalid(names.bucket, "must only have letters, digits, dots and dashes");
    }
    let endpoint = needed(names.endpoint)?;
    if !endpoint.starts_with("https://") && !endpoint.starts_with("http://") {
        return invalid(names.endpoint, "must be an address that starts with https:// or http://");
    }
    let limit_gb = names.limit_gb.map_or(Ok(0), |var| parse_u64_env(lookup, var, 0))?;
    let limit_bytes = match limit_gb {
        0 => None,
        gb => Some(gb.saturating_mul(1 << 30)),
    };
    Ok(Some(S3Settings {
        endpoint,
        bucket,
        region: value(names.region).unwrap_or_else(|| "us-east-1".to_string()),
        access_key: needed(names.access_key)?,
        secret_key: needed(names.secret_key)?,
        limit_bytes,
    }))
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

/// `true` for one reverse proxy, or how many there are one behind the other.
fn parse_proxies(
    lookup: impl Fn(&str) -> Option<String>,
    var: &'static str,
) -> Result<usize, ConfigError> {
    match lookup(var).unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "false" => Ok(0),
        "true" => Ok(1),
        number => number.parse().ok().filter(|proxies| *proxies <= 10).ok_or_else(|| ConfigError::InvalidEnv {
            var,
            message: "must be true, false or a number of proxies up to 10".to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn backups_go_to_one_place_that_is_not_the_one_of_the_files() {
        let mut map = HashMap::from([("DATABASE_URL", "postgres://x"), ("API_TOKEN", "t")]);
        for (pieces, backups) in [("S3_ENDPOINT", "BACKUP_S3_ENDPOINT"), ("S3_ACCESS_KEY", "BACKUP_S3_ACCESS_KEY"), ("S3_SECRET_KEY", "BACKUP_S3_SECRET_KEY")] {
            map.insert(pieces, "https://s3.example.com/");
            map.insert(backups, "https://S3.example.com");
        }
        map.insert("S3_BUCKET", "files");
        let load = |map: &HashMap<&str, &str>| Config::from_lookup(|k| map.get(k).map(ToString::to_string));
        assert!(load(&map).unwrap().backup_s3.is_none());
        map.insert("BACKUP_S3_BUCKET", "files");
        assert!(load(&map).unwrap_err().to_string().contains("gone together"));
        map.insert("BACKUP_S3_BUCKET", "copies");
        let cfg = load(&map).unwrap();
        assert_eq!(cfg.backup_s3.unwrap().bucket, "copies");
        map.insert("BACKUP_DIR", "/backup");
        assert!(load(&map).unwrap_err().to_string().contains("one of the two"));
        map.remove("BACKUP_DIR");
        map.remove("BACKUP_S3_SECRET_KEY");
        assert!(matches!(load(&map), Err(ConfigError::MissingEnv("BACKUP_S3_SECRET_KEY"))));
    }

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
        assert_eq!((custom.trust_proxy, cfg.trust_proxy), (1, 0));
        for (typed, proxies) in [("2", Some(2)), ("0", Some(0)), ("False", Some(0)), ("-1", None), ("yes", None)] {
            map.insert("TRUST_PROXY", typed.to_string());
            let cfg = Config::from_lookup(|k| map.get(k).cloned());
            assert_eq!(cfg.ok().map(|cfg| cfg.trust_proxy), proxies, "{typed}");
        }

        let dbg = format!("{custom:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(!dbg.contains("postgres://"));
    }
}
