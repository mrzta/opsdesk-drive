//! Readable copies for other apps, such as a PDF viewer. They are in a folder that only this person can
//! open, and go away when the app closes or the person signs out.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use drive_ffi::NodeSummary;

use crate::{places::Places, transfers::safe_name};

/// Where the copy of this version of a file belongs. The folder is made, the file is not.
pub fn place_for(places: &Places, node: &NodeSummary) -> io::Result<PathBuf> {
    make_private(&places.opened())?;
    let folder = places.opened().join(format!("{}-{}", node.node_id, node.version));
    fs::create_dir_all(&folder)?;
    Ok(folder.join(safe_name(&node.name)))
}

/// Changes to a copy would be lost, so programs are told that they cannot save there.
pub fn protect(copy: &Path) -> io::Result<()> {
    let mut permissions = fs::metadata(copy)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(copy, permissions)
}

pub fn clear(places: &Places) -> io::Result<()> {
    match fs::remove_dir_all(places.opened()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The small pictures of photos, for whoever signs out.
pub fn clear_previews(places: &Places) -> io::Result<()> {
    match fs::remove_dir_all(places.previews()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn make_private(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if let Some(above) = folder.parent() {
        fs::create_dir_all(above)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(folder) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))
        }
        made => made,
    }
}

#[cfg(not(unix))]
fn make_private(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::node;

    #[test]
    fn copies_are_private_read_only_and_can_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let of = |name: &str| dir.path().join(name);
        let places = Places { config: of("config"), data: of("data"), cache: of("cache"), runtime: of("run"), home: of("home") };
        clear(&places).unwrap();

        let copy = place_for(&places, &node("id", None, "../a/b.txt", false)).unwrap();
        assert!(copy.starts_with(places.opened().join("id-1")));
        fs::write(&copy, "text").unwrap();
        protect(&copy).unwrap();
        assert!(fs::metadata(&copy).unwrap().permissions().readonly());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(places.opened()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        clear(&places).unwrap();
        assert!(!places.opened().exists());
    }
}
