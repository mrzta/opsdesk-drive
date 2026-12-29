//! Which local files and folders sync leaves alone.
//!
//! Windows, Office and browsers leave temporary files behind all the time. Those names are
//! always skipped, and the user can add glob patterns in `settings.json` (`IgnorePatterns`).
//!
//! Ignoring applies only to items that are not stored yet. Something already in the vault is
//! still shown and can still be downloaded, edited, moved, or renamed even if a pattern added
//! later matches its name. Ignored files are simply not uploaded, so renaming one to an ordinary
//! name makes it upload on the next run.
//!
//! Pattern rules:
//! - Case is ignored, like Windows file names.
//! - `*` matches any run of characters except a path separator, `?` matches one character.
//! - `**` as a whole path segment matches zero or more folders.
//! - A pattern without `/` matches an item name anywhere in the folder.
//! - A pattern with `/` matches a path relative to the synced folder (a leading `/` is allowed).
//! - A trailing `/` matches folders only. Matching a folder also ignores everything inside it.
//! - Both `/` and `\` are path separators, and empty or blank patterns are ignored.

use std::path::{Component, Path};

use crate::settings::Settings;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Pattern {
    /// No path separator: matches any file or folder name at any depth.
    Name { glob: String, dir_only: bool },
    /// Has a path separator: matched against paths relative to the synced folder.
    Path {
        segments: Vec<String>,
        dir_only: bool,
    },
}

impl Pattern {
    fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut text = trimmed.replace('\\', "/");
        // A leading "./" only says "from the root", which every pattern already means.
        text = text.trim_start_matches("./").to_string();
        let dir_only = text.ends_with('/');
        if dir_only {
            let end = text.trim_end_matches('/').len();
            text.truncate(end);
        }
        if text.is_empty() {
            return None;
        }
        let anchored = text.starts_with('/');
        if anchored {
            let rest = text.trim_start_matches('/').to_string();
            if rest.is_empty() {
                return None;
            }
            text = rest;
        }
        if !anchored && !text.contains('/') {
            return Some(Self::Name {
                glob: text.to_lowercase(),
                dir_only,
            });
        }
        let segments: Vec<String> = text
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(str::to_lowercase)
            .collect();
        if segments.is_empty() {
            return None;
        }
        Some(Self::Path {
            segments,
            dir_only,
        })
    }
}

/// Built-in and user ignore patterns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    patterns: Vec<Pattern>,
}

impl Rules {
    /// Built-in rules plus the user's patterns. Bad or blank patterns are ignored.
    pub fn new<I, S>(patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            patterns: patterns
                .into_iter()
                .filter_map(|pattern| Pattern::parse(pattern.as_ref()))
                .collect(),
        }
    }

    pub fn from_settings(settings: &Settings) -> Self {
        Self::new(&settings.ignore_patterns)
    }

    /// Whether `path` (relative to the synced folder) is ignored. `is_dir` matters for patterns
    /// ending in `/`. A matching folder also makes all paths below it ignored.
    pub fn ignores(&self, path: &Path, is_dir: bool) -> bool {
        let parts: Vec<String> = path
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().to_lowercase()),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            return false;
        }

        for (index, part) in parts.iter().enumerate() {
            let component_is_dir = index + 1 < parts.len() || is_dir;
            if is_builtin_lower(part) {
                return true;
            }
            for pattern in &self.patterns {
                if let Pattern::Name { glob, dir_only } = pattern
                    && (!dir_only || component_is_dir)
                    && match_segment(glob, part)
                {
                    return true;
                }
            }
        }

        for pattern in &self.patterns {
            let Pattern::Path {
                segments,
                dir_only,
            } = pattern
            else {
                continue;
            };
            for depth in 1..=parts.len() {
                let component_is_dir = depth < parts.len() || is_dir;
                if *dir_only && !component_is_dir {
                    continue;
                }
                if match_path(segments, &parts[..depth]) {
                    return true;
                }
            }
        }
        false
    }

    /// Whether a local item is left out of sync. Only items that are not stored yet can be
    /// ignored, so a pattern added later never hides something already in the vault.
    pub fn should_skip(&self, path: &Path, is_dir: bool, already_stored: bool) -> bool {
        !already_stored && self.ignores(path, is_dir)
    }
}

/// Built-in temporary, lock and system names, without allocating a lowercase copy.
fn is_builtin_lower(lower: &str) -> bool {
    lower == "desktop.ini"
        || lower == "thumbs.db"
        || lower.starts_with("~$")
        || lower.starts_with(".~")
        || [
            ".tmp",
            ".crdownload",
            ".partial",
            ".part",
            ".download",
            ".opdownload",
        ]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// Whether `name` is a built-in temporary, lock or system file name. Does not check user
/// patterns; use [`Rules`] for that.
pub fn is_builtin_name(name: &str) -> bool {
    is_builtin_lower(&name.to_lowercase())
}

/// Match one path segment against a glob where `*` is any run of characters and `?` is one.
fn match_segment(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut retry) = (None, 0usize);
    while ni < name.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == name[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            pi += 1;
            retry = ni;
        } else if let Some(at) = star {
            pi = at + 1;
            retry += 1;
            ni = retry;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// Match path segments where a pattern segment of `**` stands for zero or more segments.
fn match_path(pattern: &[String], path: &[String]) -> bool {
    let mut rows = vec![vec![false; path.len() + 1]; pattern.len() + 1];
    rows[0][0] = true;
    for (index, part) in pattern.iter().enumerate() {
        let row = index + 1;
        if part == "**" {
            let mut column = 0;
            while column <= path.len() {
                let zero_segments = rows[row - 1][column];
                let one_more = column > 0 && rows[row][column - 1];
                rows[row][column] = zero_segments || one_more;
                column += 1;
            }
        } else {
            let mut column = 1;
            while column <= path.len() {
                rows[row][column] =
                    rows[row - 1][column - 1] && match_segment(part, &path[column - 1]);
                column += 1;
            }
        }
    }
    rows[pattern.len()][path.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    fn rules(patterns: &[&str]) -> Rules {
        Rules::new(patterns)
    }

    fn ignored(rules: &Rules, path: &str, is_dir: bool) -> bool {
        rules.ignores(Path::new(path), is_dir)
    }

    #[test]
    fn built_in_windows_and_office_files_are_ignored() {
        let rules = Rules::default();
        for name in [
            "~$report.docx",
            "~$budget.xlsx",
            "document.tmp",
            "DOC.TMP",
            "Thumbs.db",
            "thumbs.db",
            "Desktop.ini",
            "DESKTOP.INI",
            ".~lock.report.odt#",
            "movie.crdownload",
            "archive.zip.partial",
            "archive.zip.part",
            "download.download",
            "video.opdownload",
        ] {
            assert!(ignored(&rules, name, false), "{name}");
            assert!(ignored(&rules, &format!("Docs/{name}"), false), "{name}");
        }
        for name in [
            "report.docx",
            "template.txt",
            "untitled",
            "notes.tmp.txt",
            "locking.txt",
            "$report.docx",
            "desktop.ini.bak",
            "thumbs.db.txt",
        ] {
            assert!(!ignored(&rules, name, false), "{name}");
        }
        // A built-in name is ignored as a folder and all the way down.
        assert!(ignored(&rules, "Thumbs.db", true));
        assert!(ignored(&rules, "Photos/Thumbs.db/image.jpg", false));
    }

    #[test]
    fn user_name_patterns_match_anywhere_and_ignore_case() {
        let rules = rules(&["*.bak", "cache", "secret-?-file"]);
        assert!(ignored(&rules, "old.BAK", false));
        assert!(ignored(&rules, "Projects/old.bak", false));
        assert!(ignored(&rules, "cache", true));
        assert!(ignored(&rules, "Projects/cache", true));
        assert!(ignored(&rules, "Projects/cache/data.bin", false));
        assert!(ignored(&rules, "secret-1-file", false));
        assert!(ignored(&rules, "x/SECRET-a-FILE", false));
        assert!(!ignored(&rules, "secret-12-file", false));
        assert!(!ignored(&rules, "cache.txt", false));
        assert!(!ignored(&rules, "backup.bak.txt", false));
    }

    #[test]
    fn the_question_mark_and_star_do_not_cross_path_separators() {
        let rules = rules(&["Docs/*.txt", "a?c"]);
        assert!(ignored(&rules, "Docs/note.txt", false));
        assert!(!ignored(&rules, "Docs/sub/note.txt", false));
        assert!(ignored(&rules, "abc", false));
        assert!(!ignored(&rules, "ac", false));
        assert!(!ignored(&rules, "abbc", false));
    }

    #[test]
    fn path_patterns_match_relative_paths_and_descendants() {
        let rules = rules(&[
            "build/output/*.log",
            "/root-only.txt",
            "docs/private",
            "a/**/z.txt",
            "foo/**",
        ]);
        assert!(ignored(&rules, "build/output/app.log", false));
        assert!(!ignored(&rules, "x/build/output/app.log", false));
        assert!(ignored(&rules, "root-only.txt", false));
        assert!(!ignored(&rules, "sub/root-only.txt", false));
        assert!(ignored(&rules, "docs/private", true));
        assert!(ignored(&rules, "docs/private/note.txt", false));
        assert!(!ignored(&rules, "docs/privateer/note.txt", false));
        assert!(ignored(&rules, "docs/private", false));
        assert!(ignored(&rules, "a/z.txt", false));
        assert!(ignored(&rules, "a/b/c/z.txt", false));
        assert!(!ignored(&rules, "a/b/c/zz.txt", false));
        assert!(ignored(&rules, "foo", true));
        assert!(ignored(&rules, "foo/deep/file.txt", false));
        assert!(!ignored(&rules, "foobar/file.txt", false));
    }

    #[test]
    fn trailing_slash_matches_folders_only() {
        let rules = rules(&["temp/", "Docs/private/"]);
        assert!(ignored(&rules, "temp", true));
        assert!(ignored(&rules, "x/temp", true));
        assert!(ignored(&rules, "x/temp/file.txt", false));
        assert!(!ignored(&rules, "x/temp", false));
        assert!(ignored(&rules, "Docs/private", true));
        assert!(ignored(&rules, "Docs/private/secret", false));
        assert!(!ignored(&rules, "Docs/private", false));
    }

    #[test]
    fn backslashes_leading_dots_and_whitespace_are_accepted() {
        let rules = rules(&[
            "build\\out\\*.log",
            "./secret/*.txt",
            "  spaced.txt  ",
            "",
            "   ",
            "/",
            "./",
        ]);
        assert!(ignored(&rules, "build/out/app.log", false));
        assert!(ignored(&rules, "secret/key.txt", false));
        assert!(ignored(&rules, "spaced.txt", false));
        assert!(!ignored(&rules, "anything.txt", false));
        assert!(!ignored(&rules, "sub/secret/key.txt", false));
        assert_eq!(rules.patterns.len(), 3);
    }

    #[test]
    fn stored_items_are_never_skipped_when_a_pattern_matches() {
        let rules = rules(&["*.tmp", "archive"]);
        let path = Path::new("archive/old.tmp");
        assert!(rules.ignores(path, false));
        assert!(!rules.should_skip(path, false, true));
        assert!(rules.should_skip(Path::new("~$report.docx"), false, false));
        assert!(!rules.should_skip(Path::new("report.docx"), false, false));
        // An ignored new file becomes uploadable as soon as it has an ordinary name.
        assert!(rules.should_skip(Path::new("draft.tmp"), false, false));
        assert!(!rules.should_skip(Path::new("draft.txt"), false, false));
        // A folder and everything under it are skipped until the folder is renamed.
        assert!(rules.should_skip(Path::new("archive/new.txt"), false, false));
        assert!(!rules.should_skip(Path::new("kept/new.txt"), false, false));
    }

    #[test]
    fn settings_patterns_are_loaded_and_bad_values_do_not_break_settings() {
        let settings: Settings = serde_json::from_str(
            r#"{"IgnorePatterns":["*.bak","build/"],"PauseOnMeteredConnections":false}"#,
        )
        .unwrap();
        assert_eq!(
            settings.ignore_patterns,
            vec!["*.bak".to_string(), "build/".to_string()]
        );
        assert!(!settings.pause_on_metered_connections);
        let rules = Rules::from_settings(&settings);
        assert!(ignored(&rules, "notes.bak", false));
        assert!(ignored(&rules, "build/x.txt", false));
        assert!(ignored(&rules, "a.tmp", false));

        let old: Settings = serde_json::from_str(r#"{"MaxUploadBytesPerSecond":100}"#).unwrap();
        assert!(old.ignore_patterns.is_empty());

        let single: Settings =
            serde_json::from_str(r#"{"IgnorePatterns":"*.log"}"#).unwrap();
        assert_eq!(single.ignore_patterns, vec!["*.log".to_string()]);

        let null: Settings = serde_json::from_str(r#"{"IgnorePatterns":null}"#).unwrap();
        assert!(null.ignore_patterns.is_empty());

        let mixed: Settings =
            serde_json::from_str(r#"{"IgnorePatterns":["*.log",5,true,null]}"#).unwrap();
        assert_eq!(mixed.ignore_patterns, vec!["*.log".to_string()]);
    }
}
