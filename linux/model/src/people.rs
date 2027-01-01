//! For the admin of a server: who else is on it, and how it is doing.

use drive_ffi::people::{Invitation, MailSettings, PersonSummary, ServerStats};

const GIGABYTE: f64 = 1e9;
const DAY: i64 = 86_400_000;

/// How things are with somebody. Times are in milliseconds since 1970.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Has not joined yet, and the invitation works for so many days.
    Invited(i64),
    InvitationRanOut,
    Paused,
    /// When they last used it, if ever.
    Joined(Option<i64>),
}

pub fn standing(person: &PersonSummary, now: i64) -> Standing {
    if person.joined_at.is_none() {
        let left = person.invite_expires_at.unwrap_or(0) - now;
        return if left > 0 {
            // A day that has begun counts as a day.
            Standing::Invited((left - 1) / DAY + 1)
        } else {
            Standing::InvitationRanOut
        };
    }
    if person.paused { Standing::Paused } else { Standing::Joined(person.last_active_at) }
}

pub fn name_of(person: &PersonSummary) -> &str {
    person.name.as_deref().unwrap_or("Unnamed")
}

/// What was typed as a limit in GB. Nothing means that there is none.
pub fn limit_from(typed: &str) -> Result<Option<u64>, &'static str> {
    let typed = typed.trim().replace(',', ".");
    if typed.is_empty() {
        return Ok(None);
    }
    let gigabytes: f64 = typed.parse().unwrap_or(0.0);
    if !(0.001..=1_000_000.0).contains(&gigabytes) {
        return Err("Type the limit as a number, such as 50.");
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(Some((gigabytes * GIGABYTE).round() as u64))
}

/// The same the other way round.
pub fn limit_text(limit: Option<u64>) -> String {
    #[allow(clippy::cast_precision_loss)]
    let text = limit.map(|bytes| format!("{:.2}", bytes as f64 / GIGABYTE)).unwrap_or_default();
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text }
}

/// Why this cannot be an email address, if so.
pub fn email_problem(email: &str) -> Option<&'static str> {
    let email = email.trim();
    (!email.is_empty() && !email.contains('@')).then_some("This is not an email address.")
}

/// What to send to somebody by hand. `until` is the day when it stops working.
pub fn message(invitation: &Invitation, until: &str) -> String {
    format!(
        "You are invited to my private cloud drive. Open this link on your phone or PC, it opens the app or \
         shows you where to get it:\n\n{}\n\nIt works once, until {until}.",
        invitation.link
    )
}

/// What is wrong with how the server should send email, if anything.
pub fn mail_problem(mail: &MailSettings) -> Option<&'static str> {
    if mail.host.is_empty() {
        Some("Type the name of the mail server first.")
    } else if !mail.sender.contains('@') {
        Some("The sender needs an email address.")
    } else if mail.warn_to.as_ref().is_some_and(|to| !to.contains('@')) {
        Some("Warnings need an email address, or leave it empty.")
    } else {
        None
    }
}

/// What the admin has to see to, the worst first.
pub fn warning(stats: &ServerStats, now: i64) -> Option<String> {
    if stats.disk_total_bytes > 0 && stats.disk_free_bytes < stats.disk_total_bytes / 20 {
        return Some("The server's disk is almost full.".to_string());
    }
    if !stats.backups_on {
        return Some("The server makes no backups. If its disk breaks, everybody's files are gone.".to_string());
    }
    if stats.last_backup_at.is_none_or(|last| now - last > 3 * DAY) {
        let text = "The last backup is more than three days old. Can the server reach the place for its backups?";
        return Some(text.to_string());
    }
    let wrong = wrong_sign_ins(stats);
    (wrong > 100).then(|| format!("There were {wrong} wrong sign-ins today. Somebody may be guessing passwords."))
}

/// Today's.
pub fn wrong_sign_ins(stats: &ServerStats) -> i64 {
    stats.days.last().map_or(0, |day| day.failed_sign_ins)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person() -> PersonSummary {
        PersonSummary {
            person_id: "p".into(),
            name: Some("Ben".into()),
            email: None,
            limit_bytes: None,
            used_bytes: 0,
            file_count: 0,
            devices: 0,
            last_active_at: None,
            created_at: 0,
            joined_at: None,
            invite_expires_at: Some(10 * DAY),
            paused: false,
        }
    }

    fn stats() -> ServerStats {
        ServerStats {
            server_version: None,
            uptime_seconds: 0,
            people: 0,
            invited: 0,
            admin_used_bytes: 0,
            used_bytes: 0,
            database_bytes: 0,
            disk_free_bytes: 50,
            disk_total_bytes: 100,
            memory_free_bytes: None,
            memory_total_bytes: None,
            load: None,
            processors: 1,
            backups_on: true,
            last_backup_at: Some(9 * DAY),
            mail_ready: false,
            warns: true,
            days: Vec::new(),
        }
    }

    #[test]
    fn an_invitation_counts_down_and_runs_out() {
        assert_eq!(standing(&person(), 3 * DAY), Standing::Invited(7));
        assert_eq!(standing(&person(), 10 * DAY - 1), Standing::Invited(1));
        assert_eq!(standing(&person(), 10 * DAY), Standing::InvitationRanOut);
        let joined = PersonSummary { joined_at: Some(1), last_active_at: Some(5), ..person() };
        assert_eq!(standing(&joined, 99 * DAY), Standing::Joined(Some(5)));
        assert_eq!(standing(&PersonSummary { paused: true, ..joined }, 0), Standing::Paused);
    }

    #[test]
    fn a_limit_is_typed_in_gigabytes() {
        assert_eq!(limit_from(" "), Ok(None));
        assert_eq!(limit_from("50"), Ok(Some(50_000_000_000)));
        assert_eq!(limit_from("0,5"), Ok(Some(500_000_000)));
        for wrong in ["0", "-3", "much", "1e9", "NaN", "inf"] {
            assert!(limit_from(wrong).is_err(), "{wrong}");
        }
        assert_eq!(limit_text(None), "");
        assert_eq!(limit_text(Some(50_000_000_000)), "50");
        assert_eq!(limit_text(Some(500_000_000)), "0.5");
        // As the Windows app sets them.
        assert_eq!(limit_text(Some(50 << 30)), "53.69");
    }

    #[test]
    fn the_worst_comes_first() {
        let now = 10 * DAY;
        assert_eq!(warning(&stats(), now), None);
        assert!(warning(&ServerStats { disk_free_bytes: 4, backups_on: false, ..stats() }, now).unwrap().contains("almost full"));
        assert!(warning(&ServerStats { backups_on: false, ..stats() }, now).unwrap().contains("no backups"));
        assert!(warning(&ServerStats { last_backup_at: None, ..stats() }, now).unwrap().contains("three days"));
        assert!(warning(&stats(), 13 * DAY).unwrap().contains("three days"));
    }

    #[test]
    fn an_address_needs_its_sign() {
        assert_eq!(email_problem(""), None);
        assert_eq!(email_problem("ben@example.com"), None);
        assert!(email_problem("ben").is_some());
    }
}
