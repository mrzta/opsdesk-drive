//! Finds and downloads new versions of the Android app, which has no shop to do it.
//!
//! Android itself refuses an update that is not signed with the key of the installed app.

use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    time::Duration,
};

use serde::Deserialize;

use crate::{DriveError, check_response, public_builder};

const LATEST: &str = "https://api.github.com/repos/mrzta/opsdesk-drive/releases/latest";
/// Where people can get it by hand.
pub const RELEASES_PAGE: &str = "https://github.com/mrzta/opsdesk-drive/releases/latest";
/// Signed with the lasting key. Test builds have another name, and a new key each time.
const APK: &str = "OpsDeskDrive-android.apk";
const TEST_APK: &str = "OpsDeskDrive-android-test.apk";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRelease {
    pub version: String,
    /// `None` if it cannot be installed over the current one.
    pub apk: Option<Apk>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Apk {
    pub url: String,
    pub size: u64,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// The newest release with an Android app, if it is newer than `current`.
pub fn newer_android_release(current: &str) -> Result<Option<AppRelease>, DriveError> {
    // A build that is not a release has nothing to compare with.
    if number(current).is_none() {
        return Ok(None);
    }
    let resp = client(Duration::from_secs(20))?.get(LATEST).send()?;
    Ok(pick(current, check_response(resp)?.json()?))
}

fn pick(current: &str, release: Release) -> Option<AppRelease> {
    if number(&release.tag_name)? <= number(current)? {
        return None;
    }
    let find = |name: &str| release.assets.iter().find(|asset| asset.name == name);
    // The app is added to a release some minutes after the release itself appears.
    let apk = match (find(APK), find(TEST_APK)) {
        (Some(asset), _) => Some(Apk {
            url: asset.browser_download_url.clone(),
            size: asset.size,
        }),
        (None, Some(_)) => None,
        (None, None) => return None,
    };
    Some(AppRelease { version: release.tag_name, apk })
}

fn number(version: &str) -> Option<Vec<u64>> {
    version.strip_prefix('v')?.split('.').map(|part| part.parse().ok()).collect()
}

/// Download to `path`, telling `progress` the percentage. Leaves nothing there if it fails.
pub fn download_apk(apk: &Apk, path: &Path, progress: impl Fn(u64)) -> Result<(), DriveError> {
    let result = fetch(apk, path, progress);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn fetch(apk: &Apk, path: &Path, progress: impl Fn(u64)) -> Result<(), DriveError> {
    let resp = client(Duration::from_secs(1800))?.get(&apk.url).send()?;
    let mut body = check_response(resp)?.take(apk.size + 1);
    let mut file = File::create(path)?;
    let mut buffer = vec![0; 128 * 1024];
    let mut done = 0;
    loop {
        let read = body.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        done += read as u64;
        progress(done * 100 / apk.size.max(1));
    }
    if done != apk.size {
        return Err(DriveError::Integrity {
            message: "the update did not arrive complete".to_string(),
        });
    }
    Ok(file.sync_all()?)
}

fn client(timeout: Duration) -> Result<reqwest::blocking::Client, DriveError> {
    Ok(public_builder()
        .user_agent("OpsDeskDrive")
        .https_only(true)
        // GitHub keeps the files themselves at another address.
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(timeout)
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, names: &[&str]) -> Release {
        let assets = names.iter().map(|name| Asset {
            name: name.to_string(),
            size: 7,
            browser_download_url: format!("https://example.com/{name}"),
        });
        Release { tag_name: tag.into(), assets: assets.collect() }
    }

    #[test]
    fn only_newer_releases_with_an_app_are_offered() {
        let offer = |current, tag, names: &[&str]| pick(current, release(tag, names));
        assert!(offer("v0.1.9", "v0.1.10", &[APK]).unwrap().apk.is_some());
        assert_eq!(offer("v0.1.10", "v0.1.10", &[APK]), None);
        assert_eq!(offer("v0.1.10", "v0.1.9", &[APK]), None);
        assert_eq!(offer("development", "v0.1.9", &[APK]), None);
        assert_eq!(offer("v0.1.9", "v0.1.10", &["OpsDeskDrive-Setup-x64-v0.1.10.exe"]), None);
        // A test build has a key of its own, so Android would refuse it.
        assert_eq!(offer("v0.1.9", "v0.1.10", &[TEST_APK]).unwrap().apk, None);
        assert!(offer("v0.1.9", "v0.1.10", &[TEST_APK, APK]).unwrap().apk.is_some());
    }
}
