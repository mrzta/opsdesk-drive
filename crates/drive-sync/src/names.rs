//! Turning stored names into names Windows accepts, one per item in a folder.

use std::collections::HashSet;

const MAX_LEN: usize = 200;

/// A valid Windows file name as close to `name` as possible. The result never contains a path
/// separator and is never `.` or `..`, so it cannot point outside its folder.
pub fn safe_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    if out.encode_utf16().count() > MAX_LEN {
        let (stem, ext) = split(&out);
        let ext = if ext.encode_utf16().count() < 20 { ext } else { "" };
        let mut budget = MAX_LEN - ext.encode_utf16().count();
        let stem: String = stem
            .chars()
            .take_while(|c| {
                let fits = budget >= c.len_utf16();
                budget -= c.len_utf16().min(budget);
                fits
            })
            .collect();
        out = stem + ext;
    }
    out.truncate(out.trim_end_matches(['.', ' ']).len());
    let device = split(&out).0.split('.').next().unwrap_or("").trim_end();
    let reserved = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|r| r.eq_ignore_ascii_case(device))
        || (device.chars().count() == 4
            && device.is_char_boundary(3)
            && ["COM", "LPT"].iter().any(|r| r.eq_ignore_ascii_case(&device[..3]))
            && device.ends_with(['1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³']));
    if out.is_empty() || reserved {
        out.insert(0, '_');
    }
    out
}

/// `safe_name(name)`, with ` (2)`, ` (3)`… added if `taken` (lowercase names) already has it.
pub fn free_name(name: &str, taken: &HashSet<String>) -> String {
    let base = safe_name(name);
    let (stem, ext) = split(&base);
    (1u32..)
        .map(|n| match n {
            1 => base.clone(),
            n => format!("{stem} ({n}){ext}"),
        })
        .find(|candidate| !taken.contains(&candidate.to_lowercase()))
        .expect("some number is free")
}

/// Name for the local copy of a file that was edited in two places at once.
pub fn conflict_name(name: &str) -> String {
    let (stem, ext) = split(name);
    format!("{stem} (conflicting copy){ext}")
}

/// Files that programs and Windows leave around and that should never be uploaded.
pub fn is_ignored(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == "desktop.ini"
        || lower == "thumbs.db"
        || lower.starts_with("~$")
        || lower.starts_with(".~")
        || [".tmp", ".crdownload", ".partial", ".part"]
            .iter()
            .any(|ext| lower.ends_with(ext))
}

fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_valid_and_stay_inside_their_folder() {
        for (raw, want) in [
            ("report.pdf", "report.pdf"),
            ("a/b\\c:d.txt", "a_b_c_d.txt"),
            ("..", "_"),
            ("../../x", ".._.._x"),
            ("", "_"),
            ("trailing. ", "trailing"),
            ("con", "_con"),
            ("NUL.txt", "_NUL.txt"),
            ("nul.tar.gz", "_nul.tar.gz"),
            ("COM1", "_COM1"),
            ("COMé", "COMé"),
            ("comet.txt", "comet.txt"),
            ("día €.txt", "día €.txt"),
        ] {
            assert_eq!(safe_name(raw), want, "{raw:?}");
        }
        let long = safe_name(&format!("{}.docx", "é😀".repeat(400)));
        assert!(long.encode_utf16().count() <= MAX_LEN && long.ends_with(".docx"));
    }

    #[test]
    fn duplicates_get_numbers() {
        let taken = HashSet::from(["a.txt".to_string(), "a (2).txt".to_string()]);
        assert_eq!(free_name("A.txt", &taken), "A (3).txt");
        assert_eq!(free_name("b", &taken), "b");
    }

    #[test]
    fn temporary_files_are_ignored() {
        assert!(is_ignored("~$report.docx") && is_ignored("Desktop.ini") && is_ignored("x.TMP"));
        assert!(!is_ignored("report.docx") && !is_ignored("template"));
    }
}
