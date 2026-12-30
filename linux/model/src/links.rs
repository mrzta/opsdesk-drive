//! What is shared with people who have no account: links to files and folders, and requests, which are
//! links that let others send files into a folder.

use drive_ffi::{DriveClient, DriveError, FileRequestSummary, NodeSummary, ShareSummary};

use crate::library::Library;

const DAY: i64 = 86_400;

/// For how long a link works, in days. `None` is until somebody turns it off.
pub const LASTING: [(Option<i64>, &str); 4] =
    [(Some(1), "1 day"), (Some(7), "7 days"), (Some(30), "30 days"), (None, "Until I turn it off")];

/// The largest file that others may send, in bytes.
pub const LARGEST: [(u64, &str); 4] = [
    (100_000_000, "100 MB"),
    (1_000_000_000, "1 GB"),
    (10_000_000_000, "10 GB"),
    (100_000_000_000, "100 GB"),
];

/// A link that opens something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub id: String,
    /// `None` if it is in the trash or gone.
    pub node: Option<NodeSummary>,
    pub place: String,
    pub until: Option<i64>,
    /// To hand it out again. `None` for one that was made before links were kept.
    pub url: Option<String>,
    pub has_password: bool,
    /// Whether the server lets it end at another time.
    pub can_change_end: bool,
}

/// A link that brings files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub folder: Option<NodeSummary>,
    /// Arrived, but not in the folder yet.
    pub waiting: u64,
    pub received: u64,
    pub most: u32,
    pub until: Option<i64>,
    pub ended: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared {
    pub links: Vec<Link>,
    pub requests: Vec<Request>,
}

impl Shared {
    pub fn ask(drive: &DriveClient, library: &Library, now: i64) -> Result<Self, DriveError> {
        Ok(Self::new(drive.list_shares()?, drive.list_file_requests()?, library, now))
    }

    pub fn new(
        mut links: Vec<ShareSummary>,
        mut requests: Vec<FileRequestSummary>,
        library: &Library,
        now: i64,
    ) -> Self {
        links.sort_by_key(|link| std::cmp::Reverse(link.created));
        requests.sort_by_key(|request| std::cmp::Reverse(request.created));
        let links = links
            .into_iter()
            // Those that ran out open nothing, so there is nothing to turn off.
            .filter(|link| link.expires.is_none_or(|until| until > now))
            .map(|link| {
                let node = library.get(&link.node_id).cloned();
                Link {
                    id: link.share_id,
                    place: node.as_ref().map(|node| library.place(node)).unwrap_or_default(),
                    node,
                    until: link.expires,
                    url: link.url,
                    has_password: link.has_password,
                    can_change_end: link.can_change_end,
                }
            })
            .collect();
        let requests = requests
            .into_iter()
            .map(|request| Request {
                id: request.request_id,
                folder: library.get(&request.folder_id).cloned(),
                waiting: request.uploads_pending,
                received: request.uploads_received,
                most: request.max_files,
                ended: request.ended || request.expires_at.is_some_and(|until| until <= now),
                until: request.expires_at,
            })
            .collect();
        Self { links, requests }
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty() && self.requests.is_empty()
    }

    /// Files from others that are not in their folder yet.
    pub fn waiting(&self) -> u64 {
        self.requests.iter().map(|request| request.waiting).sum()
    }
}

impl Request {
    /// Such as "3 new files · 5 of 20 received".
    pub fn state(&self) -> String {
        let new = match self.waiting {
            0 => String::new(),
            1 => "1 new file · ".to_string(),
            count => format!("{count} new files · "),
        };
        match self.received {
            0 => "Nothing arrived yet".to_string(),
            count => format!("{new}{count} of {} received", self.most),
        }
    }
}

/// Makes a link and gives its address. The server cannot read it.
pub fn share(
    drive: &DriveClient,
    node: &NodeSummary,
    days: Option<i64>,
    password: &str,
    now: i64,
) -> Result<String, DriveError> {
    let (id, until) = (node.node_id.clone(), end_of(days, now));
    let password = (!password.is_empty()).then(|| password.to_string());
    let made = if node.is_dir {
        drive.share_folder_with_password(id, until, password)
    } else {
        drive.share_file_with_password(id, until, password)
    };
    made.map(|made| made.url)
}

/// The place in [`LASTING`] that is closest to what a link has left, to begin with when that is changed.
pub fn lasting_now(until: Option<i64>, now: i64) -> usize {
    let left = until.map(|until| (until - now).max(0));
    let fits = |days: Option<i64>| match (days, left) {
        (Some(days), Some(left)) => left <= days * DAY,
        (days, _) => days.is_none(),
    };
    LASTING.iter().position(|(days, _)| fits(*days)).unwrap_or(LASTING.len() - 1)
}

/// The moment after so many days.
pub fn end_of(days: Option<i64>, now: i64) -> Option<i64> {
    days.map(|days| now + days * DAY)
}

/// "1 file" or "12 files".
pub fn files(count: usize) -> String {
    if count == 1 { "1 file".to_string() } else { format!("{count} files") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::library;

    fn link(id: &str, node: &str, created: i64, expires: Option<i64>) -> ShareSummary {
        ShareSummary {
            share_id: id.into(),
            node_id: node.into(),
            created,
            expires,
            url: (id == "new").then(|| "https://drive.example.com/s/new#key".to_string()),
            has_password: false,
            can_change_end: true,
        }
    }

    fn request(id: &str, folder: &str, pending: u64, received: u64, expires_at: Option<i64>) -> FileRequestSummary {
        FileRequestSummary {
            request_id: id.into(),
            folder_id: folder.into(),
            max_file_bytes: 1,
            max_files: 20,
            expires_at,
            created: 0,
            uploads_received: received,
            uploads_pending: pending,
            ended: id == "off",
        }
    }

    #[test]
    fn links_say_what_they_open_and_the_newest_comes_first() {
        let links = vec![
            link("old", "bill", 1, None),
            link("over", "note", 2, Some(50)),
            link("new", "gone", 3, Some(500)),
        ];
        let shared = Shared::new(links, Vec::new(), &library(), 100);
        let ids: Vec<&str> = shared.links.iter().map(|link| link.id.as_str()).collect();
        assert_eq!(ids, ["new", "old"]);
        assert!(shared.links[0].node.is_none());
        assert!(shared.links[0].url.is_some() && shared.links[1].url.is_none());
        assert_eq!(shared.links[1].place, "Work / Taxes 2026");
        assert_eq!(shared.links[1].node.as_ref().unwrap().name, "Electricity Bill.pdf");
    }

    #[test]
    fn a_request_stays_in_the_list_when_it_is_over_as_files_may_wait_there() {
        let requests = vec![request("a", "work", 3, 5, Some(50)), request("b", "work", 1, 1, None)];
        let shared = Shared::new(Vec::new(), requests, &library(), 100);
        assert_eq!(shared.waiting(), 4);
        assert!(shared.requests[0].ended && !shared.requests[1].ended);
        assert!(Shared::new(Vec::new(), vec![request("off", "work", 1, 1, None)], &library(), 0).requests[0].ended);
        assert_eq!(shared.requests[0].state(), "3 new files · 5 of 20 received");
        assert_eq!(shared.requests[1].state(), "1 new file · 1 of 20 received");
        assert_eq!(Shared::new(Vec::new(), vec![request("c", "x", 0, 0, None)], &library(), 0).requests[0].state(), "Nothing arrived yet");
        assert!(!shared.is_empty() && Shared::default().is_empty());
    }

    #[test]
    fn a_link_ends_after_whole_days() {
        assert_eq!(end_of(Some(7), 1_000), Some(1_000 + 604_800));
        assert_eq!(end_of(None, 1_000), None);
        for (left, at) in [(Some(5), 0), (Some(DAY), 0), (Some(DAY + 1), 1), (Some(20 * DAY), 2), (Some(90 * DAY), 3), (None, 3)] {
            assert_eq!(lasting_now(left.map(|left| 1_000 + left), 1_000), at);
        }
    }
}
