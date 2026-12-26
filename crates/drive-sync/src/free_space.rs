//! Deciding which downloaded files can safely go back to being online-only.
//!
//! Like OneDrive's storage sense: files that have not been opened for a while can be made
//! online-only again, and a low disk forces the same for every eligible file. The vault copy is
//! never changed, so opening a file later downloads it again.
//!
//! Safety rules:
//! - Only files that are fully uploaded and unchanged since the last sync are chosen.
//! - Files marked "Always keep on this device" are never chosen.
//! - Files that are already online-only, folders, and files with no stored copy are left alone.
//! - When the PC does not know when a file was last opened, only the low disk rule may choose it.

use std::path::PathBuf;

use crate::settings::Settings;

pub const DAY_SECONDS: u64 = 24 * 60 * 60;
/// The only ages offered by the setting.
pub const AGE_CHOICES: [u32; 3] = [14, 30, 60];
pub const DEFAULT_AGE_DAYS: u32 = 30;
/// One GiB, matching the initial setting in the app.
pub const DEFAULT_LOW_SPACE_BYTES: u64 = 1024 * 1024 * 1024;

/// What the user chose about automatic free up space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub enabled: bool,
    /// Days without opening before a file is made online-only.
    pub age_days: u32,
    /// Always free up space when less than this much disk space is free. Zero turns this off.
    pub low_space_bytes: u64,
}

impl Policy {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            enabled: settings.free_up_space,
            age_days: allowed_age_days(settings.free_up_space_after_days),
            low_space_bytes: settings.free_up_space_below_free_bytes,
        }
    }

    /// Whether the disk is low enough that age no longer matters.
    pub fn low_on_space(&self, free_bytes: u64) -> bool {
        self.low_space_bytes > 0 && free_bytes < self.low_space_bytes
    }
}

/// Unknown values from an edited settings file fall back to the safest offered age.
fn allowed_age_days(days: u32) -> u32 {
    if AGE_CHOICES.contains(&days) {
        days
    } else {
        DEFAULT_AGE_DAYS
    }
}

/// What is known locally about one file on this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: PathBuf,
    pub is_dir: bool,
    /// There is a stored item for this file, so its contents are in the vault.
    pub uploaded: bool,
    /// Local changes have not been uploaded yet.
    pub edited: bool,
    /// Marked "Always keep on this device".
    pub pinned: bool,
    /// Contents are not on this disk already.
    pub online_only: bool,
    pub size: u64,
    /// Seconds since 1970 when this PC last saw the file used, or `None` if unknown.
    pub last_opened: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Files to make online-only, oldest used first.
    pub files: Vec<PathBuf>,
    pub bytes: u64,
    /// Disk was below the chosen free-space amount, so age was not required.
    pub low_space: bool,
}

/// Choose the files that may be made online-only now.
pub fn plan(files: &[LocalFile], policy: &Policy, free_bytes: u64, now: u64) -> Plan {
    let low_space = policy.enabled && policy.low_on_space(free_bytes);
    let mut plan = Plan {
        low_space,
        ..Plan::default()
    };
    if !policy.enabled {
        return plan;
    }
    let age = u64::from(allowed_age_days(policy.age_days)) * DAY_SECONDS;
    let mut chosen: Vec<&LocalFile> = files
        .iter()
        .filter(|file| eligible(file))
        .filter(|file| low_space || old_enough(file, now, age))
        .collect();
    chosen.sort_by(|a, b| {
        a.last_opened
            .unwrap_or(u64::MAX)
            .cmp(&b.last_opened.unwrap_or(u64::MAX))
            .then_with(|| a.path.cmp(&b.path))
    });
    for file in chosen {
        plan.files.push(file.path.clone());
        plan.bytes = plan.bytes.saturating_add(file.size);
    }
    plan
}

fn eligible(file: &LocalFile) -> bool {
    !file.is_dir
        && file.uploaded
        && !file.edited
        && !file.pinned
        && !file.online_only
        && file.size > 0
}

fn old_enough(file: &LocalFile, now: u64, age_seconds: u64) -> bool {
    file.last_opened
        .is_some_and(|opened| now.saturating_sub(opened) >= age_seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn file(name: &str) -> LocalFile {
        LocalFile {
            path: PathBuf::from(name),
            is_dir: false,
            uploaded: true,
            edited: false,
            pinned: false,
            online_only: false,
            size: 100,
            last_opened: Some(NOW),
        }
    }

    fn policy(age_days: u32, low_space_bytes: u64) -> Policy {
        Policy {
            enabled: true,
            age_days,
            low_space_bytes,
        }
    }

    fn days(days: u64) -> u64 {
        days * DAY_SECONDS
    }

    #[test]
    fn default_setting_is_off_and_chooses_nothing() {
        let settings = Settings::default();
        let policy = Policy::from_settings(&settings);
        assert!(!policy.enabled);
        assert_eq!(policy.age_days, DEFAULT_AGE_DAYS);
        assert_eq!(policy.low_space_bytes, DEFAULT_LOW_SPACE_BYTES);
        let old = LocalFile {
            last_opened: Some(NOW - days(365)),
            ..file("old.txt")
        };
        // Even a nearly full disk does nothing until the user turns the setting on.
        let plan = plan(&[old], &policy, 0, NOW);
        assert!(plan.files.is_empty());
        assert_eq!(plan.bytes, 0);
        assert!(!plan.low_space);
    }

    #[test]
    fn age_choices_require_that_many_days_without_opening() {
        for age in AGE_CHOICES {
            let recent = LocalFile {
                last_opened: Some(NOW - days(u64::from(age)) + 1),
                ..file("recent.txt")
            };
            let old = LocalFile {
                last_opened: Some(NOW - days(u64::from(age))),
                ..file("old.txt")
            };
            let plan = plan(&[recent, old], &policy(age, 0), u64::MAX, NOW);
            assert_eq!(plan.files, vec![PathBuf::from("old.txt")], "age {age}");
            assert_eq!(plan.bytes, 100);
        }
    }

    #[test]
    fn app_setting_names_are_read() {
        let settings: Settings = serde_json::from_str(
            r#"{"FreeUpSpace":true,"FreeUpSpaceAfterDays":60,"FreeUpSpaceBelowFreeBytes":123}"#,
        )
        .unwrap();
        let policy = Policy::from_settings(&settings);
        assert!(policy.enabled);
        assert_eq!(policy.age_days, 60);
        assert_eq!(policy.low_space_bytes, 123);
    }

    #[test]
    fn unknown_age_falls_back_to_the_default() {
        let settings = Settings {
            free_up_space: true,
            free_up_space_after_days: 1,
            ..Settings::default()
        };
        let from_settings = Policy::from_settings(&settings);
        assert_eq!(from_settings.age_days, DEFAULT_AGE_DAYS);

        // A hand-built policy is held to the same choices.
        let recent = LocalFile {
            last_opened: Some(NOW - days(2)),
            ..file("two-days.txt")
        };
        assert!(
            plan(std::slice::from_ref(&recent), &policy(1, 0), u64::MAX, NOW)
                .files
                .is_empty()
        );
        let old = LocalFile {
            last_opened: Some(NOW - days(30)),
            ..recent
        };
        assert_eq!(
            plan(&[old], &policy(1, 0), u64::MAX, NOW).files,
            vec![PathBuf::from("two-days.txt")]
        );
    }

    #[test]
    fn only_uploaded_unchanged_unpinned_files_are_chosen() {
        let base = LocalFile {
            last_opened: Some(NOW - days(90)),
            ..file("ok.txt")
        };
        assert_eq!(
            plan(std::slice::from_ref(&base), &policy(14, 0), u64::MAX, NOW).files,
            vec![PathBuf::from("ok.txt")]
        );

        let unsafe_files = [
            LocalFile {
                is_dir: true,
                ..base.clone()
            },
            LocalFile {
                uploaded: false,
                ..base.clone()
            },
            LocalFile {
                edited: true,
                ..base.clone()
            },
            LocalFile {
                pinned: true,
                ..base.clone()
            },
            LocalFile {
                online_only: true,
                ..base.clone()
            },
            LocalFile {
                size: 0,
                ..base.clone()
            },
        ];
        for file in unsafe_files {
            let plan = plan(&[file], &policy(14, 0), u64::MAX, NOW);
            assert!(plan.files.is_empty(), "chose an unsafe file");
        }
    }

    #[test]
    fn low_disk_frees_recent_files_but_still_respects_safety() {
        let recent = LocalFile {
            last_opened: Some(NOW),
            ..file("recent.txt")
        };
        let pinned = LocalFile {
            pinned: true,
            last_opened: Some(NOW),
            ..file("pinned.txt")
        };
        let edited = LocalFile {
            edited: true,
            last_opened: Some(NOW),
            ..file("edited.txt")
        };
        let low = plan(&[recent, pinned, edited], &policy(60, 1000), 999, NOW);
        assert!(low.low_space);
        assert_eq!(low.files, vec![PathBuf::from("recent.txt")]);

        // At the threshold there is still enough room, so age applies again.
        let enough = plan(
            &[LocalFile {
                last_opened: Some(NOW),
                ..file("recent.txt")
            }],
            &policy(60, 1000),
            1000,
            NOW,
        );
        assert!(!enough.low_space);
        assert!(enough.files.is_empty());
    }

    #[test]
    fn low_disk_rule_can_be_turned_off() {
        let recent = file("recent.txt");
        let plan = plan(&[recent], &policy(14, 0), 0, NOW);
        assert!(!plan.low_space);
        assert!(plan.files.is_empty());
    }

    #[test]
    fn unknown_last_opened_is_only_chosen_when_disk_is_low() {
        let unknown = LocalFile {
            last_opened: None,
            ..file("unknown.txt")
        };
        assert!(
            plan(std::slice::from_ref(&unknown), &policy(14, 0), u64::MAX, NOW)
                .files
                .is_empty()
        );
        let plan = plan(&[unknown], &policy(14, 1000), 1, NOW);
        assert_eq!(plan.files, vec![PathBuf::from("unknown.txt")]);
    }

    #[test]
    fn oldest_files_are_chosen_first() {
        let newest = LocalFile {
            last_opened: Some(NOW - days(20)),
            ..file("newest.txt")
        };
        let oldest = LocalFile {
            last_opened: Some(NOW - days(200)),
            ..file("oldest.txt")
        };
        let middle = LocalFile {
            last_opened: Some(NOW - days(60)),
            ..file("middle.txt")
        };
        let plan = plan(&[newest, oldest, middle], &policy(14, 0), u64::MAX, NOW);
        assert_eq!(
            plan.files,
            vec![
                PathBuf::from("oldest.txt"),
                PathBuf::from("middle.txt"),
                PathBuf::from("newest.txt"),
            ]
        );
    }

    #[test]
    fn future_timestamps_are_not_treated_as_old() {
        let future = LocalFile {
            last_opened: Some(NOW + days(10)),
            ..file("future.txt")
        };
        assert!(
            plan(&[future], &policy(14, 0), u64::MAX, NOW)
                .files
                .is_empty()
        );
    }
}
