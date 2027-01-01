//! Shared folders beside the drive. Each is synced as a drive of its own, with its own folder, key and notes, so
//! nothing can get from one into another.

use std::path::{Path, PathBuf};

use crate::names::safe_name;

/// They are all in here, next to the folder of the drive and never in it.
pub const PLACE: &str = "OpsDesk Drive Shared";

/// Where a shared folder goes that has none here yet. `is_free` knows which places are taken.
pub fn place_for(home: &Path, name: &str, is_free: impl Fn(&Path) -> bool) -> PathBuf {
    let place = home.join(PLACE);
    let name = safe_name(name);
    std::iter::once(name.clone())
        .chain((2..).map(|n| format!("{name} ({n})")))
        .map(|name| place.join(name))
        .find(|path| is_free(path))
        .expect("some name is free")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_gets_a_place_of_its_own_beside_the_drive() {
        let home = Path::new("home");
        let first = home.join(PLACE).join("Family");
        assert_eq!(place_for(home, "Family", |_| true), first);
        assert_eq!(place_for(home, "Family", |path| path != first), home.join(PLACE).join("Family (2)"));
        // A name is somebody else's word, and leads nowhere else.
        for name in ["../../x", "..", "a/b", r"C:\x", ""] {
            let path = place_for(home, name, |_| true);
            assert_eq!(path.parent(), Some(home.join(PLACE).as_path()), "{name}");
            assert!(path.file_name().is_some(), "{name}");
        }
    }
}
