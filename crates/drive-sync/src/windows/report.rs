//! Collects the facts and private values for a problem report on Windows.

use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{Context, Result};
use serde::Deserialize;
use uuid::Uuid;

use super::account::{data_dir, Account};
use crate::{
    redact::Redactor,
    report::{self, Counts, Report},
};

#[derive(Default, Deserialize)]
struct StatusFile {
    #[serde(default)]
    state: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    activity: Vec<String>,
    #[serde(default)]
    files_left: usize,
}

/// Write a redacted report to `path` for the app to show the user or for a person to inspect.
pub fn write(path: &Path, app_version: &str, windows_version: &str) -> Result<()> {
    let dir = data_dir()?;
    let (redactor, counts) = collect_private_values(&dir);
    let status = read_status(&dir);
    let log = report::read_file_tail(&dir.join("sync.log"), report::MAX_LOG_BYTES)
        .unwrap_or_default();
    let recent_errors = find_recent_errors(&log, &status);
    let data = Report {
        app_version,
        sync_version: env!("CARGO_PKG_VERSION"),
        windows_version,
        sync_state: &status.state,
        sync_message: &status.message,
        counts: Counts {
            files_waiting: status.files_left,
            ..counts
        },
        activity: &status.activity,
        recent_errors: &recent_errors,
        log: &log,
    };
    let bytes = report::build_zip(&data, &redactor)?;
    fs::write(path, bytes).with_context(|| "could not write the problem report")?;
    Ok(())
}

fn collect_private_values(dir: &Path) -> (Redactor, Counts) {
    let mut redactor = Redactor::new();
    let mut counts = Counts::default();

    for name in [
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "USERNAME",
        "COMPUTERNAME",
    ] {
        if let Ok(value) = std::env::var(name) {
            redactor.add_secret(&value);
        }
    }
    redactor.add_secret(&dir.to_string_lossy());
    if let Ok(program) = std::env::current_exe() {
        redactor.add_secret(&program.to_string_lossy());
    }

    if let Some(account) = Account::load() {
        redactor.add_server(&account.server);
        redactor.add_secret(&account.session_token);
        redactor.add_secret(&account.kek);
    }

    let settings_path = dir.join("settings.json");
    if let Ok(bytes) = fs::read(&settings_path)
        && let Ok(settings) = serde_json::from_slice::<serde_json::Value>(&bytes)
    {
        if let Some(email) = settings.get("Email").and_then(|value| value.as_str()) {
            redactor.add_secret(email);
        }
        if let Some(server) = settings.get("ServerUrl").and_then(|value| value.as_str()) {
            redactor.add_server(server);
        }
        for key in ["EncryptedSessionBase64", "EncryptedGitHubTokenBase64"] {
            if let Some(secret) = settings.get(key).and_then(|value| value.as_str()) {
                redactor.add_secret(secret);
            }
        }
    }

    let folders_path = dir.join("folders.json");
    if let Ok(bytes) = fs::read(&folders_path) {
        match serde_json::from_slice::<BTreeMap<String, String>>(&bytes) {
            Ok(folders) => {
                counts.synced_folders = folders.len();
                for (fingerprint, folder) in &folders {
                    redactor.add_secret(fingerprint);
                    redactor.add_secret(folder);
                    if let Some(name) = Path::new(folder).file_name().and_then(|name| name.to_str())
                    {
                        redactor.add_secret(name);
                    }
                }
            }
            Err(_) => {
                if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    && let Some(folders) = value.as_object()
                {
                    counts.synced_folders = folders.len();
                    for (fingerprint, folder) in folders {
                        redactor.add_secret(fingerprint);
                        if let Some(folder) = folder.as_str() {
                            redactor.add_secret(folder);
                        }
                    }
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("deleted-") || !name.ends_with(".json") {
                continue;
            }
            redactor.add_secret(
                name.strip_prefix("deleted-")
                    .and_then(|name| name.strip_suffix(".json"))
                    .unwrap_or(""),
            );
            if let Ok(bytes) = fs::read(&entry_path)
                && let Ok(ids) = serde_json::from_slice::<Vec<Uuid>>(&bytes)
            {
                counts.pending_deletions += ids.len();
                for id in ids {
                    let id = id.to_string();
                    redactor.add_secret(&id);
                }
            }
        }
    }

    (redactor, counts)
}

fn read_status(dir: &Path) -> StatusFile {
    match fs::read(dir.join(crate::status::FILE_NAME))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(status) => status,
        None => StatusFile {
            state: "not available".to_string(),
            message: "Syncing has not written a status yet.".to_string(),
            activity: Vec::new(),
            files_left: 0,
        },
    }
}

fn find_recent_errors(log: &str, status: &StatusFile) -> Vec<String> {
    const MAX_ERRORS: usize = 20;
    let mut log_errors: Vec<String> = Vec::new();
    for line in log.lines() {
        let body = without_timestamp(line);
        let lower = body.to_ascii_lowercase();
        if lower.starts_with("could not ")
            || lower.starts_with("stopped:")
            || lower.starts_with("cannot sync")
            || lower.contains(" error")
            || lower.contains("failed")
            || lower.contains("problem")
        {
            log_errors.push(line.to_string());
        }
    }
    let mut errors = Vec::new();
    if status.state == "problem" && !status.message.trim().is_empty() {
        errors.push(status.message.clone());
    }
    let start = log_errors.len().saturating_sub(MAX_ERRORS);
    errors.extend(log_errors.split_off(start));
    errors
}

fn without_timestamp(line: &str) -> &str {
    let digits = line
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits >= 9 && line.as_bytes().get(digits) == Some(&b' ') {
        &line[digits + 1..]
    } else {
        line
    }
}
