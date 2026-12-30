//! Turning stored names into names Windows accepts, one per item in a folder.

use std::collections::HashSet;

const MAX_LEN: usize = 200;
/// Other systems count bytes, of which they allow 255. This leaves room for a number.
const MAX_BYTES: usize = 240;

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
    out = shorten(&out, MAX_LEN, char::len_utf16);
    if cfg!(not(windows)) {
        out = shorten(&out, MAX_BYTES, char::len_utf8);
    }
    out.truncate(out.trim_end_matches(['.', ' ']).len());
    if out.is_empty() || is_reserved(&out) {
        out.insert(0, '_');
    }
    out
}

/// Whether the item stored as `stored` can be the one that is called `local` here. Only Windows has
/// to show some names differently.
pub fn is_shown_as(stored: &str, local: &str) -> bool {
    safe_name(stored) == local || cfg!(not(windows)) && stored == local
}

/// `name` cut to `max` units, keeping its extension unless that is unreasonably long.
fn shorten(name: &str, max: usize, units: fn(char) -> usize) -> String {
    let len = |text: &str| text.chars().map(units).sum::<usize>();
    if len(name) <= max {
        return name.to_string();
    }
    let (stem, ext) = match split(name) {
        (stem, ext) if ext.encode_utf16().count() < 20 => (stem, ext),
        _ => (name, ""),
    };
    let mut budget = max - len(ext);
    let stem: String = stem
        .chars()
        .take_while(|c| {
            let fits = budget >= units(*c);
            budget -= units(*c).min(budget);
            fits
        })
        .collect();
    stem + ext
}

/// Whether Windows treats `name` as a device, whatever its extension.
fn is_reserved(name: &str) -> bool {
    let device = split(name).0.split('.').next().unwrap_or("").trim_end();
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|r| r.eq_ignore_ascii_case(device))
        || (device.chars().count() == 4
            && device.is_char_boundary(3)
            && ["COM", "LPT"].iter().any(|r| r.eq_ignore_ascii_case(&device[..3]))
            && device.ends_with(['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³']))
}

/// The form in which names are compared: two names with the same result cannot share a folder.
/// Like NTFS, it maps single characters to upper case and leaves all others alone, so `ς` matches
/// `σ` but `ß` does not match `ss`.
pub fn fold(name: &str) -> String {
    name.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(upper), None) if c <= '\u{ffff}' => upper,
                _ => c,
            }
        })
        .collect()
}

/// `safe_name(name)`, with ` (2)`, ` (3)`… added if `taken` ([`fold`]ed names) already has it.
pub fn free_name(name: &str, taken: &HashSet<String>) -> String {
    let base = safe_name(name);
    let (stem, ext) = split(&base);
    (1u32..)
        .map(|n| match n {
            1 => base.clone(),
            n => format!("{stem} ({n}){ext}"),
        })
        .find(|candidate| !taken.contains(&fold(candidate)))
        .expect("some number is free")
}

/// The name to store for an item stored as `stored`, whose local name went from `old` to `new`.
/// A change of case alone must not replace the stored name with its Windows form.
pub fn renamed_to(stored: &str, old: &str, new: &str) -> String {
    if fold(old) != fold(new) || stored == old {
        new.to_string()
    } else if stored.chars().count() == old.chars().count() {
        // Only characters were substituted, so the new case can be carried over around them.
        stored
            .chars()
            .zip(old.chars().zip(new.chars()))
            .map(|(stored, (old, new))| if stored == old { new } else { stored })
            .collect()
    } else {
        // Numbered or shortened: there is no telling which case goes where.
        stored.to_string()
    }
}

/// The `\\?\` form of an absolute Windows path (in UTF-16), if the ordinary form would not reach
/// it: it is too long, or Windows would drop a trailing dot or space, or open a device instead.
/// `None` means the path can be used as it is.
pub fn verbatim(path: &[u16]) -> Option<Vec<u16>> {
    // Creating a folder fails from 248 units, before the usual limit of 260.
    const SHORT: usize = 248;
    let text = String::from_utf16_lossy(path);
    let altered = |part: &str| part.ends_with(['.', ' ']) || is_reserved(part);
    let usable = path.len() < SHORT && !text.split('\\').skip(1).any(altered);
    if usable || text.starts_with(r"\\?\") {
        return None;
    }
    let (prefix, rest) = if text.starts_with(r"\\") {
        (r"\\?\UNC\", &path[2..])
    } else if text.get(1..3) == Some(r":\") {
        (r"\\?\", path)
    } else {
        return None;
    };
    Some(prefix.encode_utf16().chain(rest.iter().copied()).collect())
}

/// Files that programs and Windows leave around and that should never be uploaded.
pub fn is_ignored(name: &str) -> bool {
    crate::ignore::is_builtin_name(name)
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
            ("what?*<>|\".txt", "what______.txt"),
            ("tab\there", "tab_here"),
            ("..", "_"),
            ("../../x", ".._.._x"),
            ("", "_"),
            (".hidden", ".hidden"),
            ("trailing. ", "trailing"),
            ("con", "_con"),
            ("CON .txt", "_CON .txt"),
            ("CONOUT$", "_CONOUT$"),
            ("NUL.txt", "_NUL.txt"),
            ("nul.tar.gz", "_nul.tar.gz"),
            ("COM1", "_COM1"),
            ("lpt0.log", "_lpt0.log"),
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
        let taken = HashSet::from([fold("a.txt"), fold("a (2).txt")]);
        assert_eq!(free_name("A.txt", &taken), "A (3).txt");
        assert_eq!(free_name("b", &taken), "b");
    }

    #[test]
    fn names_that_windows_sees_as_equal_get_numbers() {
        for (there, new, want) in [
            ("Report.TXT", "report.txt", "report (2).txt"),
            ("ΟΔΟΣ", "οδος", "οδος (2)"),
            ("οδοσ", "οδος", "οδος (2)"),
            ("strasse", "straße", "straße"),
            ("a.txt", "a.txt. ", "a (2).txt"),
            ("a_b", "a:b", "a_b (2)"),
        ] {
            assert_eq!(free_name(new, &HashSet::from([fold(there)])), want, "{new:?}");
        }
    }

    #[test]
    fn renames_keep_what_windows_could_not_show() {
        for (stored, old, new, want) in [
            ("a.txt", "a.txt", "A.txt", "A.txt"),
            ("a:b.txt", "a_b.txt", "a_b.txt", "a:b.txt"),
            ("a:b.txt", "a_b.txt", "A_b.txt", "A:b.txt"),
            ("same.txt", "same (2).txt", "Same (2).txt", "same.txt"),
            ("dot.", "dot", "Dot", "dot."),
            ("a:b.txt", "a_b.txt", "c.txt", "c.txt"),
        ] {
            assert_eq!(renamed_to(stored, old, new), want, "{stored:?} {new:?}");
        }
    }

    #[test]
    fn long_names_keep_what_tells_them_apart() {
        let odd = safe_name(&format!("{}.{}", "a".repeat(190), "b".repeat(30)));
        assert_eq!(odd, format!("{}.{}", "a".repeat(190), "b".repeat(9)));
    }

    #[cfg(not(windows))]
    #[test]
    fn long_names_fit_where_bytes_are_counted() {
        for part in ["é", "語", "😀", "a"] {
            let name = safe_name(&format!("{}.docx", part.repeat(300)));
            assert!(name.len() <= MAX_BYTES && name.ends_with(".docx"), "{name}");
        }
    }

    #[test]
    fn a_stored_name_matches_what_is_shown_for_it() {
        assert!(is_shown_as("a:b.txt", "a_b.txt") && is_shown_as("a.txt", "a.txt"));
        assert!(!is_shown_as("a.txt", "A.txt"));
        assert_eq!(is_shown_as("a:b.txt", "a:b.txt"), cfg!(not(windows)));
    }

    #[test]
    fn only_paths_windows_would_miss_are_made_verbatim() {
        let changed = |path: &str| {
            let wide: Vec<u16> = path.encode_utf16().collect();
            verbatim(&wide).map(|w| String::from_utf16(&w).unwrap())
        };
        assert_eq!(changed(r"C:\Users\me\Drive\a.txt"), None);
        assert_eq!(changed("C:\\Drive\\"), None);
        let deep = format!(r"C:\Drive\{}", "a".repeat(260));
        assert_eq!(changed(&deep), Some(format!(r"\\?\{deep}")));
        assert_eq!(changed(&format!(r"\\?\{deep}")), None);
        let share = format!(r"\\host\share\{}", "a".repeat(260));
        assert_eq!(changed(&share), Some(format!(r"\\?\UNC\{}", &share[2..])));
        for odd in [r"C:\Drive\dot.", r"C:\Drive\space \x", r"C:\Drive\nul.txt"] {
            assert_eq!(changed(odd), Some(format!(r"\\?\{odd}")));
        }
    }

    #[test]
    fn temporary_files_are_ignored() {
        assert!(is_ignored("~$report.docx") && is_ignored("Desktop.ini") && is_ignored("x.TMP"));
        assert!(!is_ignored("report.docx") && !is_ignored("template"));
    }
}
