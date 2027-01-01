//! Work on the machine itself. This program runs in a container, and the installer has to run beside it, where the
//! files, the ports and the timer are. So Docker starts another container for each piece of work, which steps out
//! into the machine and runs the installer there. It goes on if this page is closed.

use std::{collections::BTreeMap, process::Stdio};

use serde::Serialize;
use tokio::process::Command;

/// There is only one at a time, as Docker gives a name once.
const WORK: &str = "opsdesk-drive-setup-work";
/// Waits for the work that is left when this page ends, and takes it away.
const TIDY: &str = "opsdesk-drive-setup-tidy";
const INSTALLER: &str = "/usr/share/opsdesk-drive/install.sh";
/// Given on to the installer if they are set. Only tests and special cases need them.
const PASSED_ON: [&str; 12] = [
    "VERSION", "DRIVE_IMAGE", "OPSDESK_RELEASES", "OPSDESK_SOURCE", "OPSDESK_IMAGE", "INSTALL_DIR", "UNIT_DIR", "LOCK",
    "WAIT_TRIES", "MODEL_URL", "MODEL_FILES", "SKIP_DNS_CHECK",
];

/// One of the things that the installer shall do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Script {
    /// With these options.
    Install(Vec<String>),
    /// The newest version, as the timer does at night.
    Update,
    /// Takes the other container away as soon as it is finished.
    TidyUp,
}

/// What the installer said, and whether it worked.
#[derive(Debug, Clone, Serialize)]
pub struct Work {
    pub what: String,
    pub running: bool,
    pub worked: bool,
    pub said: String,
}

#[derive(Debug, Clone)]
pub struct Host {
    /// The image that this runs from, for the other containers.
    image: String,
    /// The port of the machine that leads here.
    pub port: u16,
}

async fn docker(args: &[&str]) -> Result<String, String> {
    let done = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|err| format!("Docker cannot be started: {err}"))?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_string();
    if done.status.success() { Ok(text(&done.stdout)) } else { Err(text(&done.stderr)) }
}

/// What runs in the other container: a way out of it, and the installer on its input. The names of the settings
/// are passed on, and so are their values, without being seen in the list of programs.
fn steps_out(script: &Script) -> (String, &[String]) {
    let (then, args): (_, &[String]) = match script {
        Script::Install(args) => (format!("-s -- \"$@\" < {INSTALLER}"), args),
        Script::Update => ("-c 'exec bash \"${INSTALL_DIR:-/opt/opsdesk-drive}/update.sh\"' < /dev/null".to_string(), &[]),
        Script::TidyUp => (format!("-c 'docker wait {WORK}; docker rm {WORK}' < /dev/null"), &[]),
    };
    // All in one, so that the installer's messages and errors come in their order.
    (format!("exec nsenter -t 1 -m -u -i -n -- bash {then} 2>&1"), args)
}

/// The last lines of `docker logs`, which can have those of another program in between.
fn why_not(said: &str) -> String {
    if said.contains("nsenter") || said.contains("bash: not found") || said.contains("No such file") {
        return "This works on a server with Debian or Ubuntu, and not with Docker Desktop on Windows or a Mac.".to_string();
    }
    let errors: Vec<&str> = said.lines().skip_while(|line| !line.starts_with("ERROR: ")).collect();
    match errors.as_slice() {
        [] => said.lines().last().unwrap_or("It did not work, and there is no message.").to_string(),
        lines => lines.iter().map(|line| line.trim_start_matches("ERROR: ").trim()).collect::<Vec<_>>().join(" "),
    }
}

/// The `name=value` lines of the installer. Everything else is for people.
fn facts(said: &str) -> BTreeMap<String, String> {
    said.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
        .map(|(name, value)| (name.to_string(), value.trim().to_string()))
        .collect()
}

impl Host {
    /// Looks at the container that this runs in.
    pub async fn find() -> Result<Self, String> {
        let me = std::env::var("HOSTNAME").map_err(|_| "This only runs in a container of Docker.".to_string())?;
        let format = r#"{{.Image}} {{with index .NetworkSettings.Ports "8443/tcp"}}{{(index . 0).HostPort}}{{end}}"#;
        let found = docker(&["inspect", "--type", "container", "-f", format, &me]).await.map_err(|err| {
            format!("This has to reach Docker. Was '-v /var/run/docker.sock:/var/run/docker.sock' left out?\n{err}")
        })?;
        let (image, port) = found.split_once(' ').unwrap_or((&found, ""));
        let port = port.trim().parse().map_err(|_| "Nobody can open the page. Was '-p 8443:8443' left out?".to_string())?;
        Ok(Self { image: image.to_string(), port })
    }

    fn command(&self, script: &Script, secrets: &[(&str, String)], more: &[&str]) -> Command {
        let (line, args) = steps_out(script);
        let mut command = Command::new("docker");
        command.args(["run", "--privileged", "--pid", "host", "--network", "none", "--entrypoint", "/bin/sh"]).args(more);
        for (name, value) in secrets {
            // Docker takes the value from its own surroundings, so nobody sees it in the list of programs.
            command.env(name, value).args(["-e", name]);
        }
        for name in PASSED_ON.iter().filter(|name| std::env::var_os(name).is_some()) {
            command.args(["-e", name]);
        }
        let path = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
        command.args(["-e", path, "-e", "HOME=/root", &self.image, "-c", &line, "sh"]).args(args);
        command.stdin(Stdio::null()).kill_on_drop(true);
        command
    }

    /// Asks the installer something that takes a moment, and waits for the answer.
    pub async fn ask(&self, what: &[&str]) -> Result<BTreeMap<String, String>, String> {
        let args = ["--for-page"].iter().chain(what).map(|arg| arg.to_string()).collect();
        let only_here = ["--rm", "--log-driver", "none"];
        let answer = self.command(&Script::Install(args), &[], &only_here).output().await.map_err(|err| err.to_string())?;
        let said = [answer.stdout, answer.stderr].concat();
        let said = String::from_utf8_lossy(&said);
        if answer.status.success() { Ok(facts(&said)) } else { Err(why_not(&said)) }
    }

    /// Starts something that takes longer. [`Self::work`] says how it is going.
    pub async fn start(&self, what: &str, script: &Script, secrets: &[(&str, String)]) -> Result<(), String> {
        if self.work().await?.is_some_and(|work| work.running) {
            return Err("Something else is being done right now. Wait until it is finished.".to_string());
        }
        self.forget().await?;
        let label = format!("opsdesk-drive.what={what}");
        let started = self
            .command(script, secrets, &["-d", "--name", WORK, "--label", &label, "--log-driver", "json-file"])
            .output()
            .await
            .map_err(|err| err.to_string())?;
        if started.status.success() {
            return Ok(());
        }
        // Otherwise it would look like work that is about to start. Docker refuses this for one that runs.
        let _ = docker(&["rm", WORK]).await;
        Err(why_not(&String::from_utf8_lossy(&started.stderr)))
    }

    /// What was started last, also by a page before this one. `None` if that was read and put away.
    pub async fn work(&self) -> Result<Option<Work>, String> {
        let name = format!("name=^{WORK}$");
        if docker(&["ps", "-aq", "--filter", &name]).await?.is_empty() {
            return Ok(None);
        }
        let format = r#"{{.State.Status}} {{.State.ExitCode}} {{index .Config.Labels "opsdesk-drive.what"}}"#;
        // First, so that nothing is missing of what it said before it ended.
        let state = docker(&["inspect", "-f", format, WORK]).await?;
        let mut state = state.splitn(3, ' ');
        let (status, code) = (state.next().unwrap_or_default(), state.next().unwrap_or_default());
        let running = ["created", "running"].contains(&status);
        let said = docker(&["logs", WORK]).await?;
        Ok(Some(Work {
            what: state.next().unwrap_or_default().to_string(),
            running,
            worked: !running && code == "0",
            said,
        }))
    }

    /// Takes away what the last work said, which can have a password in it.
    pub async fn forget(&self) -> Result<(), String> {
        if self.work().await?.is_some_and(|work| !work.running) {
            docker(&["rm", WORK]).await?;
        }
        Ok(())
    }

    /// When the page begins. Somebody is here again for what the last one has left.
    pub async fn arrive(&self) -> Result<(), String> {
        let _ = docker(&["rm", "-f", TIDY]).await;
        // Made and never started, as when the machine went down just then.
        let (name, never) = (format!("name=^{WORK}$"), "status=created");
        if !docker(&["ps", "-aq", "--filter", &name, "--filter", never]).await?.is_empty() {
            docker(&["rm", WORK]).await?;
        }
        Ok(())
    }

    /// When the page ends. What is being done goes on, and nothing of it stays when it is finished.
    pub async fn leave(&self) -> Result<(), String> {
        self.forget().await?;
        if self.work().await?.is_none() {
            return Ok(());
        }
        let _ = docker(&["rm", "-f", TIDY]).await;
        let alone = ["-d", "--rm", "--name", TIDY, "--log-driver", "none"];
        let started = self.command(&Script::TidyUp, &[], &alone).output().await.map_err(|err| err.to_string())?;
        if started.status.success() { Ok(()) } else { Err(why_not(&String::from_utf8_lossy(&started.stderr))) }
    }

    /// One that never reaches Docker.
    #[cfg(test)]
    pub fn pretend() -> Self {
        Self { image: "sha256:x".to_string(), port: 8443 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_told_from_what_is_for_people() {
        let found = facts("==> Looking\npublic_ip=203.0.113.5\nA line = with this\nname=drive.example.com\nfound=\nPATH=x\nfree=3 = 4");
        let found: Vec<_> = found.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        assert_eq!(found, [("found", ""), ("free", "3 = 4"), ("name", "drive.example.com"), ("public_ip", "203.0.113.5")]);
    }

    #[test]
    fn says_why_something_did_not_work() {
        assert_eq!(why_not("==> Starting...\nERROR: Port 80 is used.\n  Stop the other program."), "Port 80 is used. Stop the other program.");
        assert_eq!(why_not("first\nlast"), "last");
        assert!(why_not("nsenter: failed to execute bash: No such file or directory").contains("Debian or Ubuntu"));
        assert!(!why_not("").is_empty());
    }

    #[test]
    fn nothing_that_somebody_typed_is_in_the_command_line() {
        let args = vec!["x; rm -rf /".to_string()];
        let script = Script::Install(args.clone());
        let (line, given) = steps_out(&script);
        assert!(!line.contains("rm -rf") && line.contains("\"$@\""));
        assert_eq!(given, args);
        let command = Host::pretend().command(&script, &[("BACKUP_S3_SECRET_KEY", "hidden".into())], &[]);
        let shown: Vec<_> = command.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert!(shown.contains(&"BACKUP_S3_SECRET_KEY".to_string()) && !shown.iter().any(|arg| arg.contains("hidden")));
        assert_eq!(shown.last().unwrap(), "x; rm -rf /");
    }

    #[test]
    fn work_that_is_left_is_taken_away_when_it_is_finished() {
        let (line, given) = steps_out(&Script::TidyUp);
        // Not by force, so that it can never end work that still runs.
        assert!(line.contains(&format!("docker wait {WORK}; docker rm {WORK}'")), "{line}");
        assert!(given.is_empty());
    }
}
