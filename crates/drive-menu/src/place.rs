//! Which items get menu entries.

/// The vaults' folders listed in `folders.json`.
pub fn folders(json: &[u8]) -> Vec<String> {
    let Ok(serde_json::Value::Object(folders)) = serde_json::from_slice(json) else {
        return Vec::new();
    };
    folders
        .values()
        .filter_map(|folder| folder.as_str().map(str::to_string))
        .collect()
}

/// Whether `path` is below `root`. Windows does not tell upper from lower case in names.
pub fn is_inside(root: &str, path: &str) -> bool {
    let root = root.trim_end_matches('\\').to_lowercase();
    path.to_lowercase()
        .strip_prefix(&root)
        .and_then(|rest| rest.strip_prefix('\\'))
        .is_some_and(|rest| !rest.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_items_inside_the_folder_count() {
        let root = r"C:\Users\a\OpsDesk Drive";
        assert!(is_inside(root, r"C:\Users\a\OpsDesk Drive\a.txt"));
        assert!(is_inside(root, r"c:\users\A\opsdesk drive\sub\b.txt"));
        assert!(!is_inside(root, root));
        assert!(!is_inside(root, r"C:\Users\a\OpsDesk Drive\"));
        assert!(!is_inside(root, r"C:\Users\a\OpsDesk Drive - host\a.txt"));
        assert!(!is_inside(root, r"C:\Users\a\Elsewhere\a.txt"));
    }

    #[test]
    fn folders_are_read_from_the_file_of_the_sync_program() {
        assert_eq!(folders(br#"{"ab12": "C:\\Users\\a\\OpsDesk Drive"}"#), [r"C:\Users\a\OpsDesk Drive"]);
        assert!(folders(b"").is_empty());
        assert!(folders(b"[]").is_empty());
    }
}
