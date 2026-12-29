//! Builds the redacted problem report and its zip archive.
//!
//! The report is plain text so the user can read every word before saving it. The zip uses
//! stored (uncompressed) entries so it needs no extra crate, and its contents are small because
//! the log is limited to the newest part.

use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use crate::redact::Redactor;

/// The most of the program log included in a report.
pub const MAX_LOG_BYTES: usize = 64 * 1024;
const LOG_OMITTED: &str = "[Earlier log lines were left out.]\n";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Files on this device that still need to be uploaded.
    pub files_waiting: usize,
    /// Folders in File Explorer tied to a vault.
    pub synced_folders: usize,
    /// Deletions made here that have not reached the server yet.
    pub pending_deletions: usize,
}

pub struct Report<'a> {
    pub app_version: &'a str,
    pub sync_version: &'a str,
    pub windows_version: &'a str,
    pub sync_state: &'a str,
    pub sync_message: &'a str,
    pub counts: Counts,
    pub activity: &'a [String],
    pub recent_errors: &'a [String],
    pub log: &'a str,
}

/// Keep only the newest part of a log, starting at a whole line.
pub fn limit_log_tail(log: &str, max_bytes: usize) -> String {
    if log.len() <= max_bytes {
        return log.to_string();
    }
    let keep = max_bytes.saturating_sub(LOG_OMITTED.len());
    if keep == 0 {
        return String::new();
    }
    let mut start = log.len() - keep;
    while start < log.len() && !log.is_char_boundary(start) {
        start += 1;
    }
    if let Some(newline) = log[start..].find('\n') {
        start += newline + 1;
    } else {
        start = log.len();
    }
    let mut out = String::with_capacity(LOG_OMITTED.len() + log.len() - start);
    out.push_str(LOG_OMITTED);
    out.push_str(&log[start..]);
    out
}

/// Read the newest part of a log file without loading the whole file.
pub fn read_file_tail(path: &Path, max_bytes: usize) -> io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len <= max_bytes as u64 {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    let keep = max_bytes.saturating_sub(LOG_OMITTED.len());
    if keep == 0 {
        return Ok(String::new());
    }
    file.seek(SeekFrom::Start(len - keep as u64))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if let Some(newline) = text.find('\n') {
        text.drain(..=newline);
    } else {
        text.clear();
    }
    let mut out = String::with_capacity(LOG_OMITTED.len() + text.len());
    out.push_str(LOG_OMITTED);
    out.push_str(&text);
    Ok(out)
}

/// The readable part of the report, shown to the user before saving.
pub fn render_summary(report: &Report<'_>, redactor: &Redactor) -> String {
    let limited_log = limit_log_tail(report.log, MAX_LOG_BYTES);
    let log_lines = limited_log
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    let mut out = String::new();
    out.push_str("OpsDesk Drive problem report\n");
    out.push_str("============================\n\n");
    out.push_str(
        "Personal details such as names, paths, email addresses, server addresses, \
         identifiers and tokens have been removed.\n\n",
    );

    out.push_str("Versions\n--------\n");
    let _ = writeln!(
        out,
        "OpsDesk Drive app: {}",
        redactor.redact(report.app_version)
    );
    let _ = writeln!(out, "Sync program: {}", redactor.redact(report.sync_version));
    let _ = writeln!(
        out,
        "Windows: {}\n",
        redactor.redact(report.windows_version)
    );

    out.push_str("Sync state\n----------\n");
    let _ = writeln!(out, "State: {}", redactor.redact(report.sync_state));
    let _ = writeln!(out, "Message: {}", redactor.redact(report.sync_message));
    let _ = writeln!(
        out,
        "Files waiting to upload: {}\n",
        report.counts.files_waiting
    );

    out.push_str("Counts\n------\n");
    let _ = writeln!(
        out,
        "Synced folders on this device: {}",
        report.counts.synced_folders
    );
    let _ = writeln!(
        out,
        "Deletions waiting to sync: {}",
        report.counts.pending_deletions
    );
    let _ = writeln!(
        out,
        "Recent activity entries: {}",
        report.activity.len()
    );
    let _ = writeln!(out, "Recent errors: {}", report.recent_errors.len());
    let _ = writeln!(out, "Log lines included: {log_lines}\n");

    out.push_str("Recent errors\n-------------\n");
    if report.recent_errors.is_empty() {
        out.push_str("(none)\n");
    } else {
        for line in report.recent_errors {
            let _ = writeln!(out, "- {}", redactor.redact(line));
        }
    }

    out.push_str("\nRecent activity\n---------------\n");
    if report.activity.is_empty() {
        out.push_str("(none)\n");
    } else {
        for line in report.activity {
            let _ = writeln!(out, "- {}", redactor.redact(line));
        }
    }
    out
}

/// The zip a user saves: a readable summary and the cleaned, limited log.
pub fn build_zip(report: &Report<'_>, redactor: &Redactor) -> io::Result<Vec<u8>> {
    let summary = render_summary(report, redactor);
    let log = redactor.redact(&limit_log_tail(report.log, MAX_LOG_BYTES));
    let entries = [("report.txt", summary.as_str()), ("sync.log", log.as_str())];
    let mut bytes = Vec::new();
    write_zip(&mut bytes, &entries)?;
    Ok(bytes)
}

/// Write a small zip using stored entries.
pub fn write_zip<W: Write>(out: &mut W, entries: &[(&str, &str)]) -> io::Result<()> {
    let mut central = Vec::new();
    let mut offset = 0u64;
    for (name, contents) in entries {
        let name = name.as_bytes();
        let data = contents.as_bytes();
        let crc = crc32(data);
        let name_len = u16::try_from(name.len()).map_err(|_| invalid("name is too long"))?;
        let data_len = u32::try_from(data.len()).map_err(|_| invalid("entry is too large"))?;
        let local_offset = u32::try_from(offset).map_err(|_| invalid("archive is too large"))?;

        let mut local = Vec::with_capacity(30 + name.len());
        local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes());
        local.extend_from_slice(&0x0800u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0x0021u16.to_le_bytes());
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&data_len.to_le_bytes());
        local.extend_from_slice(&data_len.to_le_bytes());
        local.extend_from_slice(&name_len.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(name);
        out.write_all(&local)?;
        out.write_all(data)?;

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x0021u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&data_len.to_le_bytes());
        central.extend_from_slice(&data_len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name);

        offset += (30 + name.len() + data.len()) as u64;
    }

    let central_offset = u32::try_from(offset).map_err(|_| invalid("archive is too large"))?;
    let central_size = u32::try_from(central.len()).map_err(|_| invalid("archive is too large"))?;
    let count = u16::try_from(entries.len()).map_err(|_| invalid("too many entries"))?;
    out.write_all(&central)?;

    out.write_all(&0x0605_4b50u32.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.write_all(&count.to_le_bytes())?;
    out.write_all(&count.to_le_bytes())?;
    out.write_all(&central_size.to_le_bytes())?;
    out.write_all(&central_offset.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn limits_log_tail_to_whole_recent_lines() {
        let log = (0..40)
            .map(|n| format!("line {n}\n"))
            .collect::<Vec<_>>()
            .join("");
        let limited = limit_log_tail(&log, 80);
        assert!(limited.len() <= 80, "{} bytes", limited.len());
        assert!(limited.starts_with(LOG_OMITTED), "{limited:?}");
        assert!(!limited.contains("line 0\n"), "{limited:?}");
        assert!(!limited.contains("line 10\n"), "{limited:?}");
        assert!(limited.ends_with("line 39\n"), "{limited:?}");
    }

    #[test]
    fn reads_only_the_tail_of_a_log_file() {
        let dir = std::env::temp_dir().join(format!("report-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("sync.log");
        let mut log: String = (0..100).map(|n| format!("old {n}\n")).collect::<Vec<_>>().join("");
        log.push_str("new line\n");
        fs::write(&path, log).unwrap();
        let tail = read_file_tail(&path, 80).unwrap();
        assert!(tail.len() <= 80, "{} bytes", tail.len());
        assert!(tail.ends_with("new line\n"), "{tail:?}");
        assert!(!tail.contains("old 0\n"), "{tail:?}");
        assert!(!tail.contains("old 50\n"), "{tail:?}");
        assert!(tail.contains("old 99\n"), "{tail:?}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn log_tail_never_starts_in_the_middle_of_a_line() {
        for log in [
            format!("{}secret-name\n", "a".repeat(200)),
            format!("{}secret-name", "a".repeat(200)),
            format!("old line\n{}secret-name", "a".repeat(200)),
        ] {
            let limited = limit_log_tail(&log, 80);
            assert!(limited.len() <= 80, "{} bytes", limited.len());
            assert!(!limited.contains("secret-name"), "{limited:?}");
            assert!(!limited.contains("aaaa"), "{limited:?}");
        }
    }

    #[test]
    fn file_tail_never_starts_in_the_middle_of_a_line() {
        let dir = std::env::temp_dir().join(format!("report-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("sync.log");
        let log = format!("old line\n{}secret-name\n", "b".repeat(200));
        fs::write(&path, log).unwrap();
        let tail = read_file_tail(&path, 80).unwrap();
        assert!(tail.len() <= 80, "{} bytes", tail.len());
        assert!(!tail.contains("secret-name"), "{tail:?}");
        assert!(!tail.contains("bbbb"), "{tail:?}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn summary_names_every_section_and_removes_private_values() {
        let mut redactor = Redactor::new();
        redactor.add_secret("alice@example.com");
        redactor.add_server("https://drive.example.com");
        let activity = vec![
            "Updated C:\\Users\\Alice\\OpsDesk Drive\\quarterly-plan.docx".to_string(),
        ];
        let errors = vec![
            "Could not upload quarterly-plan.docx. It will be tried again.".to_string(),
        ];
        let report = Report {
            app_version: "v0.1.9",
            sync_version: "0.1.0",
            windows_version: "Microsoft Windows 10.0.26100",
            sync_state: "problem",
            sync_message: "Could not upload quarterly-plan.docx. It will be tried again.",
            counts: Counts {
                files_waiting: 2,
                synced_folders: 1,
                pending_deletions: 1,
            },
            activity: &activity,
            recent_errors: &errors,
            log: "1766400000 connected C:\\Users\\Alice\\OpsDesk Drive\n\
                  1766400001 could not upload Docs/plan.txt: server 500\n",
        };
        let summary = render_summary(&report, &redactor);
        for heading in [
            "Versions",
            "Windows:",
            "Sync state",
            "Counts",
            "Recent errors",
            "Recent activity",
            "v0.1.9",
            "10.0.26100",
            "Files waiting to upload: 2",
        ] {
            assert!(summary.contains(heading), "missing {heading} in {summary}");
        }
        for private in [
            "alice@example.com",
            "drive.example.com",
            "Users",
            "quarterly-plan",
            "Docs/plan",
        ] {
            assert!(!summary.contains(private), "{private} leaked in {summary}");
        }
    }

    #[test]
    fn crc32_matches_the_usual_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn zip_has_the_expected_stored_entries() {
        let mut redactor = Redactor::new();
        redactor.add_secret("secret-detail");
        let report = Report {
            app_version: "v0.1.9",
            sync_version: "0.1.0",
            windows_version: "Windows",
            sync_state: "up_to_date",
            sync_message: "Up to date",
            counts: Counts::default(),
            activity: &[],
            recent_errors: &[],
            log: "1766400000 connected C:\\Users\\Alice\\Drive\n",
        };
        let zip = build_zip(&report, &redactor).unwrap();
        let entries = read_zip(&zip);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, "report.txt");
        assert_eq!(entries[1].0, "sync.log");
        assert!(entries[0].1.contains("OpsDesk Drive problem report"));
        assert!(entries[1].1.contains("connected [path]"));
        assert!(!entries[1].1.contains("Alice"));
    }

    fn read_zip(bytes: &[u8]) -> Vec<(String, String)> {
        let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]) as usize;
        let u32_at = |at: usize| {
            u32::from_le_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
            ]) as usize
        };
        let crc_at = |at: usize| {
            u32::from_le_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
            ])
        };
        let mut entries = Vec::new();
        let mut at = 0usize;
        while at + 30 <= bytes.len() && u32_at(at) == 0x0403_4b50 {
            let crc = crc_at(at + 14);
            let size = u32_at(at + 18);
            let name_len = u16_at(at + 26);
            let extra_len = u16_at(at + 28);
            let name_start = at + 30;
            let data_start = name_start + name_len + extra_len;
            let data_end = data_start + size;
            let name = String::from_utf8(bytes[name_start..name_start + name_len].to_vec()).unwrap();
            let data = &bytes[data_start..data_end];
            assert_eq!(crc32(data), crc);
            entries.push((name, String::from_utf8(data.to_vec()).unwrap()));
            at = data_end;
        }
        assert_eq!(u32_at(at), 0x0201_4b50, "central directory should follow");
        entries
    }
}
