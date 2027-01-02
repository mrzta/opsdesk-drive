//! What somebody fills in on the page, and what the installer is told then. The installer checks it all once more.
//! Here it only has to be sure that a value is a value, and not another option.

use serde::Deserialize;

use crate::host::Script;

/// A bucket in S3 storage.
#[derive(Debug, Clone, Deserialize)]
pub struct Bucket {
    pub address: String,
    pub name: String,
    #[serde(default)]
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

/// Where backups go, or come from.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Folder(String),
    Bucket(Bucket),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reach {
    /// From everywhere, with a name and a certificate from Let's Encrypt.
    Internet,
    /// Behind the web server that is on the machine already, and has the certificate.
    Behind,
    /// Only in the own network, with a certificate that is made here.
    Home,
}

/// How people get to the server.
#[derive(Debug, Clone, Deserialize)]
pub struct Way {
    pub name: String,
    pub reach: Reach,
    /// The web server to share with: `docker:NAME`, or `127.0.0.1`.
    #[serde(default)]
    pub proxy: Option<String>,
    /// Whether a Caddy in a container gets its lines.
    #[serde(default)]
    pub edit_proxy: bool,
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewServer {
    #[serde(flatten)]
    pub way: Way,
    /// Docker's own, if it is missing.
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub backup: Option<Place>,
    /// Fill the new server from `backup` first.
    #[serde(default)]
    pub restore: bool,
    #[serde(default)]
    pub photo_search: bool,
    /// Let people open their drive in a browser.
    #[serde(default)]
    pub web_interface: bool,
}

/// For the server that is there.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "what", rename_all = "kebab-case")]
pub enum Wish {
    SetUp(Box<NewServer>),
    Update,
    /// The setup once more with the settings that there are, if something is wrong, or for another name.
    Again { name: String },
    TurnOff,
    TurnOn,
    Backup,
    BackupCheck,
    Login,
    /// Once more, for a backup that is not back yet. From where it was before, if there is no other place, and with
    /// the files in another folder if there is one. It replaces what is on the server.
    Restore {
        name: String,
        place: Option<Place>,
        #[serde(default)]
        folder: Option<String>,
    },
    /// Without the backup that could not be put back: with what is there, or with an empty drive.
    WithoutRestore { name: String },
    /// Another way to get to the server that is there.
    Reach(Way),
    /// Other settings than before, which also gets the newest version.
    BackupTo { name: String, place: Option<Place> },
    UpdateItself { name: String, on: bool },
    /// Whether people can open their drive in a browser.
    WebInterface { name: String, on: bool },
}

/// Names of settings, and what they are set to.
pub type Secrets = Vec<(&'static str, String)>;

/// What to run, and what the installer finds in its surroundings instead of among its options.
#[derive(Debug, PartialEq, Eq)]
pub struct Task {
    pub what: &'static str,
    pub script: Script,
    pub secrets: Secrets,
}

/// What most providers want to hear who have no regions.
const USUAL_REGION: &str = "us-east-1";

fn value(text: &str, called: &str) -> Result<String, String> {
    let text = key(text, called)?;
    if text.starts_with('-') { Err(format!("{called} cannot be used.")) } else { Ok(text) }
}

/// It goes beside the options and not among them, so it can begin like one.
fn key(text: &str, called: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.len() > 1000 || text.chars().any(char::is_control) {
        return Err(format!("{called} is missing or cannot be used."));
    }
    Ok(text.to_string())
}

/// As people paste it from the address bar of a browser.
pub fn name(text: &str) -> Result<String, String> {
    let text = text.trim().to_lowercase();
    let text = text.strip_prefix("https://").or(text.strip_prefix("http://")).unwrap_or(&text);
    let text = text.split(['/', ':']).next().unwrap_or_default().trim_end_matches('.');
    if !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        return Err("This name cannot be used. A good one is like drive.example.com".to_string());
    }
    value(text, "The name of your drive")
}

pub fn folder(text: &str) -> Result<String, String> {
    let text = value(text, "The folder")?;
    if text.starts_with('/') { Ok(text) } else { Err("Give the full path of a folder, such as /mnt/data/opsdesk-drive.".to_string()) }
}

/// The option, and what goes beside it.
fn place(place: &Place) -> Result<(String, Secrets), String> {
    match place {
        Place::Folder(path) => Ok((folder(path)?, Vec::new())),
        Place::Bucket(bucket) => {
            let region = if bucket.region.trim().is_empty() { USUAL_REGION } else { &bucket.region };
            let secrets = vec![
                ("BACKUP_S3_ENDPOINT", value(&bucket.address, "The address of the bucket")?),
                ("BACKUP_S3_REGION", value(region, "The region")?),
                ("BACKUP_S3_ACCESS_KEY", key(&bucket.access_key, "The access key")?),
                ("BACKUP_S3_SECRET_KEY", key(&bucket.secret_key, "The secret key")?),
            ];
            Ok((format!("s3://{}", value(&bucket.name, "The name of the bucket")?), secrets))
        }
    }
}

/// The name, and then each choice, also the usual ones. Otherwise those from before would stay.
fn way(way: &Way) -> Result<Vec<String>, String> {
    let (certificate, port) = match way.reach {
        Reach::Internet => ("--auto-cert", 443),
        Reach::Behind => ("--self-signed", 9443),
        Reach::Home => ("--self-signed", 443),
    };
    let proxy = match (way.reach, &way.proxy) {
        (Reach::Behind, Some(proxy)) => value(proxy, "The web server")?,
        (Reach::Behind, None) => return Err("Say which web server to share with.".to_string()),
        _ => "off".to_string(),
    };
    let port = way.port.unwrap_or(port).to_string();
    let mut args = vec![name(&way.name)?];
    args.extend([certificate, "--port", &port, "--behind-proxy", &proxy].map(String::from));
    args.extend((way.reach == Reach::Behind && way.edit_proxy).then(|| "--edit-proxy".to_string()));
    Ok(args)
}

fn set_up(new: &NewServer) -> Result<Task, String> {
    if new.restore && new.backup.is_none() {
        return Err("Say where the backup is.".to_string());
    }
    let (to, secrets) = new.backup.as_ref().map_or(Ok(("off".to_string(), Vec::new())), place)?;
    let mut args = way(&new.way)?;
    // Without a folder, they go to Docker's own.
    if let Some(path) = &new.folder {
        args.extend(["--data-dir".to_string(), folder(path)?]);
    }
    args.extend([if new.restore { "--restore-from" } else { "--backup-to" }.to_string(), to]);
    let search = if new.photo_search { "--photo-search" } else { "--no-photo-search" };
    let web = if new.web_interface { "--web-interface" } else { "--no-web-interface" };
    args.extend([search, web, "--auto-update", "--new"].map(String::from));
    Ok(Task { what: "set-up", script: Script::Install(args), secrets })
}

impl Wish {
    pub fn task(&self) -> Result<Task, String> {
        let page = |what: &'static str, then: &str| {
            let args = ["--for-page", then].map(String::from).to_vec();
            Ok(Task { what, script: Script::Install(args), secrets: Vec::new() })
        };
        match self {
            Self::SetUp(new) => set_up(new),
            Self::Update => Ok(Task { what: "update", script: Script::Update, secrets: Vec::new() }),
            Self::Again { name: server } => {
                Ok(Task { what: "again", script: Script::Install(vec![name(server)?]), secrets: Vec::new() })
            }
            Self::TurnOff => page("turn-off", "stop"),
            Self::TurnOn => page("turn-on", "start"),
            Self::Backup => page("backup", "backup"),
            Self::BackupCheck => page("backup-check", "backup-check"),
            Self::Login => page("login", "login"),
            Self::Restore { name: server, place: from, folder: to } => {
                // The installer knows where it was before, and the key of its bucket.
                let (from, secrets) = from.as_ref().map_or(Ok(("same".to_string(), Vec::new())), place)?;
                let mut args = vec![name(server)?, "--restore-from".to_string(), from];
                if let Some(path) = to {
                    args.extend(["--data-dir".to_string(), folder(path)?]);
                }
                Ok(Task { what: "restore", script: Script::Install(args), secrets })
            }
            Self::Reach(to) => Ok(Task { what: "reach", script: Script::Install(way(to)?), secrets: Vec::new() }),
            Self::WithoutRestore { name: server } => {
                let args = vec![name(server)?, "--without-restore".to_string()];
                Ok(Task { what: "without-restore", script: Script::Install(args), secrets: Vec::new() })
            }
            Self::BackupTo { name: server, place: to } => {
                let (to, secrets) = to.as_ref().map_or(Ok(("off".to_string(), Vec::new())), place)?;
                let args = vec![name(server)?, "--backup-to".to_string(), to];
                Ok(Task { what: "backup-to", script: Script::Install(args), secrets })
            }
            Self::UpdateItself { name: server, on } => {
                let option = if *on { "--auto-update" } else { "--no-auto-update" };
                let args = vec![name(server)?, option.to_string()];
                Ok(Task { what: "update-itself", script: Script::Install(args), secrets: Vec::new() })
            }
            Self::WebInterface { name: server, on } => {
                let option = if *on { "--web-interface" } else { "--no-web-interface" };
                let args = vec![name(server)?, option.to_string()];
                Ok(Task { what: "web-interface", script: Script::Install(args), secrets: Vec::new() })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn task(wish: Value) -> Result<(Vec<String>, Secrets), String> {
        let wish: Wish = serde_json::from_value(wish).unwrap();
        let task = wish.task()?;
        match task.script {
            Script::Install(args) => Ok((args, task.secrets)),
            _ => Ok((Vec::new(), task.secrets)),
        }
    }

    #[test]
    fn a_new_server_gets_each_choice() {
        let (args, secrets) = task(json!({ "what": "set-up", "name": " https://Drive.Example.com/ ", "reach": "internet", "photo_search": true })).unwrap();
        assert_eq!(
            args.join(" "),
            "drive.example.com --auto-cert --port 443 --behind-proxy off --backup-to off --photo-search --no-web-interface --auto-update --new"
        );
        assert!(secrets.is_empty());
        let (args, _) = task(json!({
            "what": "set-up", "name": "192.168.1.20", "reach": "home", "port": 9443, "folder": "/mnt/big/drive",
            "backup": { "folder": "/mnt/usb" }, "web_interface": true,
        })).unwrap();
        assert_eq!(
            args.join(" "),
            "192.168.1.20 --self-signed --port 9443 --behind-proxy off --data-dir /mnt/big/drive --backup-to /mnt/usb \
             --no-photo-search --web-interface --auto-update --new"
        );
        let (args, secrets) = task(json!({
            "what": "set-up", "name": "drive.example.com", "reach": "behind", "proxy": "docker:caddy", "edit_proxy": true, "photo_search": true,
            "restore": true, "backup": { "bucket": { "address": "https://s3.example.com", "name": "mine", "access_key": "a", "secret_key": "b" } },
        })).unwrap();
        assert_eq!(
            args.join(" "),
            "drive.example.com --self-signed --port 9443 --behind-proxy docker:caddy --edit-proxy --restore-from s3://mine \
             --photo-search --no-web-interface --auto-update --new"
        );
        assert_eq!(secrets, [
            ("BACKUP_S3_ENDPOINT", "https://s3.example.com".to_string()),
            ("BACKUP_S3_REGION", "us-east-1".to_string()),
            ("BACKUP_S3_ACCESS_KEY", "a".to_string()),
            ("BACKUP_S3_SECRET_KEY", "b".to_string()),
        ]);
    }

    #[test]
    fn a_value_is_never_an_option() {
        let new = |change: Value| {
            let mut wish = json!({ "what": "set-up", "name": "drive.example.com", "reach": "internet" });
            wish.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            task(wish)
        };
        assert!(new(json!({})).is_ok());
        for wrong in [
            json!({ "name": "--help" }), json!({ "name": "" }), json!({ "name": "a b.com" }), json!({ "name": "$(reboot).com" }),
            json!({ "folder": "--port" }), json!({ "folder": "data" }), json!({ "folder": "/a\n/b" }),
            json!({ "reach": "behind" }), json!({ "reach": "behind", "proxy": "--port" }), json!({ "restore": true }),
            json!({ "backup": { "folder": "off" } }),
            json!({ "backup": { "bucket": { "address": "https://x", "name": "", "access_key": "a", "secret_key": "b" } } }),
        ] {
            assert!(new(wrong.clone()).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_key_can_begin_with_a_dash() {
        let backup = |name: &str, key: &str| {
            let bucket = json!({ "address": "https://x", "name": name, "access_key": key, "secret_key": key });
            task(json!({ "what": "backup-to", "name": "drive.example.com", "place": { "bucket": bucket } }))
        };
        let (args, secrets) = backup("mine", "-abc").unwrap();
        assert_eq!(args.join(" "), "drive.example.com --backup-to s3://mine");
        assert_eq!(secrets[2..], [("BACKUP_S3_ACCESS_KEY", "-abc".to_string()), ("BACKUP_S3_SECRET_KEY", "-abc".to_string())]);
        assert!(backup("mine", " ").is_err() && backup("mine", "a\nb").is_err() && backup("-mine", "a").is_err());
    }

    #[test]
    fn the_server_that_is_there_is_told_what_to_do() {
        let args = |wish: Value| task(wish).unwrap().0.join(" ");
        assert_eq!(args(json!({ "what": "turn-off" })), "--for-page stop");
        assert_eq!(args(json!({ "what": "backup-to", "name": "drive.example.com", "place": null })), "drive.example.com --backup-to off");
        assert_eq!(args(json!({ "what": "update-itself", "name": "drive.example.com", "on": false })), "drive.example.com --no-auto-update");
        assert_eq!(args(json!({ "what": "web-interface", "name": "drive.example.com", "on": true })), "drive.example.com --web-interface");
        assert_eq!(args(json!({ "what": "update" })), "");
    }

    #[test]
    fn a_backup_that_is_not_back_yet() {
        let args = |wish: Value| task(wish).unwrap().0.join(" ");
        assert_eq!(args(json!({ "what": "restore", "name": "drive.example.com", "place": null })), "drive.example.com --restore-from same");
        let other = json!({ "what": "restore", "name": "drive.example.com", "place": { "folder": "/mnt/b" }, "folder": "/mnt/big/drive" });
        assert_eq!(args(other), "drive.example.com --restore-from /mnt/b --data-dir /mnt/big/drive");
        assert!(task(json!({ "what": "restore", "name": "drive.example.com", "place": null, "folder": "--new" })).is_err());
        assert_eq!(args(json!({ "what": "without-restore", "name": "drive.example.com" })), "drive.example.com --without-restore");
    }

    #[test]
    fn another_way_to_the_server_says_nothing_about_its_files() {
        let args = |wish: Value| task(wish).unwrap().0.join(" ");
        assert_eq!(args(json!({ "what": "reach", "name": "192.168.1.20", "reach": "home" })), "192.168.1.20 --self-signed --port 443 --behind-proxy off");
        let behind = json!({ "what": "reach", "name": "drive.example.com", "reach": "behind", "proxy": "127.0.0.1", "edit_proxy": false, "port": 9444 });
        assert_eq!(args(behind), "drive.example.com --self-signed --port 9444 --behind-proxy 127.0.0.1");
        assert!(task(json!({ "what": "reach", "name": "drive.example.com", "reach": "behind" })).is_err());
    }
}
