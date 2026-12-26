//! Coalesces and rate limits Windows sync notifications.

use std::{
    collections::BTreeMap,
    fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::account::data_dir;

const COOLDOWN: Duration = Duration::from_secs(60 * 60);
const PROBLEM_SECONDS: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    ChangedInTwoPlaces,
    Problem,
    SignIn,
    ManyDeleted,
    NeedsAttention,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::ChangedInTwoPlaces => "changed-in-two-places",
            Self::Problem => "problem",
            Self::SignIn => "sign-in",
            Self::ManyDeleted => "many-deleted",
            Self::NeedsAttention => "needs-attention",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "changed-in-two-places" => Some(Self::ChangedInTwoPlaces),
            "problem" => Some(Self::Problem),
            "sign-in" => Some(Self::SignIn),
            "many-deleted" => Some(Self::ManyDeleted),
            "needs-attention" => Some(Self::NeedsAttention),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub kind: Kind,
    pub title: &'static str,
    pub message: &'static str,
}

impl Notification {
    pub fn for_kind(kind: Kind) -> Self {
        match kind {
            Kind::ChangedInTwoPlaces => Self {
                kind,
                title: "Both versions kept",
                message: "The file changed in two places. Open the folder to review both versions.",
            },
            Kind::Problem => Self {
                kind,
                title: "Could not update",
                message: "Open OpsDesk Drive and try again.",
            },
            Kind::SignIn => Self {
                kind,
                title: "Sign in again",
                message: "Open OpsDesk Drive to sign in again.",
            },
            Kind::ManyDeleted => Self {
                kind,
                title: "Many files deleted",
                message: "Open the folder to check what changed.",
            },
            Kind::NeedsAttention => Self {
                kind,
                title: "Deleted items need attention",
                message: "Many files were deleted on this device. In the tray menu, choose Delete them everywhere or Put them back.",
            },
        }
    }
}

pub struct Notifier {
    last_sent: BTreeMap<Kind, SystemTime>,
    problem_since: Option<SystemTime>,
}

impl Default for Notifier {
    fn default() -> Self {
        Self {
            last_sent: load(),
            problem_since: None,
        }
    }
}

impl Notifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe_problem(&mut self, is_problem: bool, now: SystemTime) -> Option<Kind> {
        if is_problem {
            let since = *self.problem_since.get_or_insert(now);
            if now
                .duration_since(since)
                .unwrap_or_default()
                >= PROBLEM_SECONDS
            {
                return self.offer(Kind::Problem, now).then_some(Kind::Problem);
            }
        } else {
            self.problem_since = None;
        }
        None
    }

    pub fn offer(&mut self, kind: Kind, now: SystemTime) -> bool {
        if self
            .last_sent
            .get(&kind)
            .is_some_and(|last| now.duration_since(*last).unwrap_or_default() < COOLDOWN)
        {
            return false;
        }
        self.last_sent.insert(kind, now);
        save(&self.last_sent);
        true
    }

    pub fn for_activity(&mut self, activity: &[String], now: SystemTime) -> Vec<Kind> {
        let mut kinds = Vec::new();
        if activity
            .iter()
            .any(|line| line.contains("changed in two places"))
            && self.offer(Kind::ChangedInTwoPlaces, now)
        {
            kinds.push(Kind::ChangedInTwoPlaces);
        }
        let deleted = activity
            .iter()
            .filter(|line| line.starts_with("Deleted ") || line.starts_with("Removed "))
            .count();
        if deleted > 50 && self.offer(Kind::ManyDeleted, now) {
            kinds.push(Kind::ManyDeleted);
        }
        kinds
    }
}

fn timestamp(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().map(|v| v.as_secs())
}

fn load() -> BTreeMap<Kind, SystemTime> {
    let Ok(dir) = data_dir() else {
        return BTreeMap::new();
    };
    let Ok(bytes) = fs::read(dir.join("notifications.json")) else {
        return BTreeMap::new();
    };
    let Ok(saved) = serde_json::from_slice::<BTreeMap<String, u64>>(&bytes) else {
        return BTreeMap::new();
    };
    saved
        .into_iter()
        .filter_map(|(name, secs)| {
            Kind::from_name(&name).map(|kind| (kind, UNIX_EPOCH + Duration::from_secs(secs)))
        })
        .collect()
}

fn save(last_sent: &BTreeMap<Kind, SystemTime>) {
    let Ok(dir) = data_dir() else {
        return;
    };
    let saved: BTreeMap<String, u64> = last_sent
        .iter()
        .filter_map(|(kind, time)| timestamp(*time).map(|secs| (kind.name().to_string(), secs)))
        .collect();
    let _ = serde_json::to_vec(&saved)
        .ok()
        .and_then(|bytes| fs::write(dir.join("notifications.json"), bytes).ok());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_is_sent_at_most_once_an_hour() {
        let mut notifier = Notifier {
            last_sent: BTreeMap::new(),
            problem_since: None,
        };
        let start = UNIX_EPOCH + Duration::from_secs(1000);
        assert!(notifier.offer(Kind::Problem, start));
        assert!(!notifier.offer(Kind::Problem, start + Duration::from_secs(3599)));
        assert!(notifier.offer(Kind::Problem, start + Duration::from_secs(3600)));
    }

    #[test]
    fn problem_waits_for_two_minutes() {
        let mut notifier = Notifier {
            last_sent: BTreeMap::new(),
            problem_since: None,
        };
        let start = UNIX_EPOCH + Duration::from_secs(1000);
        assert_eq!(notifier.observe_problem(true, start), None);
        assert_eq!(
            notifier.observe_problem(true, start + Duration::from_secs(119)),
            None
        );
        assert_eq!(
            notifier.observe_problem(true, start + Duration::from_secs(120)),
            Some(Kind::Problem)
        );
    }

    #[test]
    fn activity_finds_conflicts_and_many_deletes() {
        let mut notifier = Notifier {
            last_sent: BTreeMap::new(),
            problem_since: None,
        };
        let now = UNIX_EPOCH + Duration::from_secs(1000);
        let mut activity = vec!["report.txt was changed in two places; your version is now copy.txt".to_string()];
        activity.extend((0..51).map(|n| format!("Deleted file-{n}.txt")));
        assert_eq!(
            notifier.for_activity(&activity, now),
            vec![Kind::ChangedInTwoPlaces, Kind::ManyDeleted]
        );
    }

    #[test]
    fn problem_notifications_give_a_next_step() {
        assert!(Notification::for_kind(Kind::Problem)
            .message
            .contains("Open OpsDesk Drive"));
        assert!(Notification::for_kind(Kind::SignIn)
            .message
            .contains("sign in"));
        assert!(Notification::for_kind(Kind::ManyDeleted)
            .message
            .contains("Open the folder"));
        assert!(Notification::for_kind(Kind::ChangedInTwoPlaces)
            .message
            .contains("Open the folder"));
    }
}
