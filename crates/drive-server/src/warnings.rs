//! What the server's owner should hear of without looking: a backup that failed or is old, a disk that is
//! nearly full, somebody at their limit. The owner's apps show a line, and the server's email says it too,
//! once a day at most for each.

use std::{path::Path, time::Duration};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    backup::{last_backup_of_everybody, Place, BACKUP_LOCK_KEY},
    error::AppError,
    events, mail,
    routes::AppState,
    storage::run_blocking,
    usage::{disk, space},
    tables::Tables,
};

/// A backup is made once a day.
const BACKUP_IS_OLD_AFTER: chrono::Duration = chrono::Duration::days(2);
/// The first one is made right after the start.
const FIRST_BACKUP_WITHIN: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Problem {
    BackupFailed,
    BackupOld,
    DiskFull,
    BackupDiskFull,
    LimitReached,
    UpdateFailed,
    StorageAway,
}

impl Problem {
    const ALL: [Problem; 7] = [
        Problem::BackupFailed,
        Problem::BackupOld,
        Problem::DiskFull,
        Problem::BackupDiskFull,
        Problem::LimitReached,
        Problem::UpdateFailed,
        Problem::StorageAway,
    ];

    pub(crate) fn kind(self) -> &'static str {
        match self {
            Problem::BackupFailed => "backup_failed",
            Problem::BackupOld => "backup_old",
            Problem::DiskFull => "disk_full",
            Problem::BackupDiskFull => "backup_disk_full",
            Problem::LimitReached => "limit_reached",
            Problem::UpdateFailed => "update_failed",
            Problem::StorageAway => "storage_away",
        }
    }

    /// One plain line, for the apps and for the mail.
    pub(crate) fn text(self) -> &'static str {
        match self {
            Problem::BackupFailed => "The last backup of the server did not work.",
            Problem::BackupOld => "The newest backup of the server is more than two days old.",
            Problem::DiskFull => "The server's disk is nearly full.",
            Problem::BackupDiskFull => "The disk for the server's backups is nearly full.",
            Problem::LimitReached => "Somebody has reached their storage limit.",
            Problem::UpdateFailed => "The server could not update itself.",
            Problem::StorageAway => "The server cannot use its S3 storage, so files can neither be opened nor stored.",
        }
    }

    pub(crate) fn of(kind: &str) -> Option<Problem> {
        Problem::ALL.into_iter().find(|problem| problem.kind() == kind)
    }
}

/// A line for the owner's apps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    pub kind: String,
    pub text: String,
}

/// Less than a twentieth of it is free, or less than 1 GiB. A disk that does not say how large it is, is not
/// judged.
pub(crate) fn nearly_full(free: u64, total: u64) -> bool {
    total > 0 && (free < total / 20 || free < 1 << 30)
}

/// Less than a hundredth of what somebody may store is left.
pub(crate) fn at_limit(used: u64, limit: Option<u64>) -> bool {
    limit.is_some_and(|limit| limit.saturating_sub(used) <= limit / 100)
}

pub(crate) fn backup_is_old(last: Option<DateTime<Utc>>, now: DateTime<Utc>, running_for: Duration) -> bool {
    match last {
        Some(made) => now - made > BACKUP_IS_OLD_AFTER,
        None => running_for > FIRST_BACKUP_WITHIN,
    }
}

/// As people read it.
pub(crate) fn size(bytes: u64) -> String {
    let (unit, name) = match bytes {
        0..0x10_0000 => (1u64 << 10, "KB"),
        0x10_0000..0x4000_0000 => (1 << 20, "MB"),
        0x4000_0000..0x100_0000_0000 => (1 << 30, "GB"),
        _ => (1 << 40, "TB"),
    };
    format!("{:.1} {name}", bytes as f64 / unit as f64)
}

/// Write down that a problem is there, with a word about it for the mail, or that it is gone.
pub(crate) async fn note(pool: &Tables, problem: Problem, detail: Option<&str>) -> Result<(), sqlx::Error> {
    let Some(detail) = detail else {
        let over = sqlx::query("UPDATE server_warnings SET present = FALSE WHERE kind = $1 AND present")
            .bind(problem.kind())
            .execute(pool)
            .await?;
        if over.rows_affected() > 0 {
            events::note(pool, "problem_over", problem.text()).await?;
        }
        return Ok(());
    };
    // What went wrong can be long, and is for one line of a mail.
    let detail: String = detail.chars().take(300).collect();
    let new: bool = sqlx::query_scalar(
        r#"
        WITH before AS (SELECT present FROM server_warnings WHERE kind = $1)
        INSERT INTO server_warnings (kind, detail) VALUES ($1, $2)
        ON CONFLICT (kind) DO UPDATE SET
            since = CASE WHEN server_warnings.present THEN server_warnings.since ELSE NOW() END,
            present = TRUE,
            detail = EXCLUDED.detail
        RETURNING NOT COALESCE((SELECT present FROM before), FALSE)
        "#,
    )
    .bind(problem.kind())
    .bind(&detail)
    .fetch_one(pool)
    .await?;
    if new {
        events::note(pool, "problem", &format!("{} {detail}", problem.text())).await?;
    }
    Ok(())
}

/// The same, where there is nobody to tell that it could not be written down.
pub(crate) async fn note_or_log(pool: &Tables, problem: Problem, detail: Option<&str>) {
    if let Err(err) = note(pool, problem, detail).await {
        tracing::error!(error = %err, problem = problem.kind(), "a warning for the owner could not be written down");
    }
}

/// What update.sh says about its last try: why it did not work, or that all is well.
pub async fn note_update(pool: impl Into<Tables>, failure: Option<&str>) -> Result<(), sqlx::Error> {
    let pool = &pool.into();
    note(pool, Problem::UpdateFailed, failure).await
}

/// Whether one of these says that the server could not update itself.
pub(crate) fn update_failed(warnings: &[Warning]) -> bool {
    warnings.iter().any(|warning| warning.kind == Problem::UpdateFailed.kind())
}

/// What is wrong now, the oldest first.
pub(crate) async fn present(pool: &Tables) -> Result<Vec<Warning>, sqlx::Error> {
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM server_warnings WHERE present ORDER BY since, kind").fetch_all(pool).await?;
    Ok(kinds
        .iter()
        .filter_map(|kind| Problem::of(kind))
        .map(|problem| Warning { kind: problem.kind().to_string(), text: problem.text().to_string() })
        .collect())
}

/// What only the one who looks at everybody's drives knows.
pub(crate) struct Seen {
    pub running_for: Duration,
    /// How many people have reached their limit.
    pub at_limit: usize,
}

/// A first backup of much can take hours, and the one before is not old meanwhile.
pub(crate) async fn backup_is_running(pool: &Tables) -> bool {
    let free = async {
        // Given back with the end of the transaction.
        let mut tx = pool.begin().await?;
        sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock_shared($1)")
            .bind(BACKUP_LOCK_KEY)
            .fetch_one(&mut *tx)
            .await
    };
    !free.await.unwrap_or(true)
}

/// Looks at the disks and the backups, writes down what is wrong, and mails what is due.
pub(crate) async fn look(main: &AppState, seen: Seen) {
    let free_of = |dir: &Path| {
        let dir = dir.to_path_buf();
        // A folder that is not there fails the backup, which is told then.
        async move { run_blocking(move || disk(&dir)).await.unwrap_or_default() }
    };
    let full = |(free, total): (u64, u64)| {
        nearly_full(free, total).then(|| format!("{} of {} are free.", size(free), size(total)))
    };
    let backups = main.blobs.backups();
    let running = backups.is_some() && backup_is_running(&main.pool).await;
    let old = match backups {
        Some(dir) if !running => {
            let last = last_backup_of_everybody(&main.pool, dir).await;
            backup_is_old(last, Utc::now(), seen.running_for).then(|| match last {
                Some(made) => format!("It was made on {}.", made.format("%Y-%m-%d at %H:%M UTC")),
                None => "There is none yet, or not of everybody.".to_string(),
            })
        }
        _ => None,
    };
    let backup_disk = match backups.and_then(Place::disk) {
        Some(dir) => full(free_of(dir).await),
        None => None,
    };
    let limit = (seen.at_limit > 0).then(|| match seen.at_limit {
        1 => "One person. People and server in the Windows app shows who.".to_string(),
        many => format!("{many} people. People and server in the Windows app shows who."),
    });
    if backups.is_none() {
        // Nothing fails any more when backups were turned off.
        note_or_log(&main.pool, Problem::BackupFailed, None).await;
    }
    let away = match main.blobs.s3() {
        Some(pieces) => pieces.time_to_write().await.err().map(|err| format!("The server says: {err}")),
        None => None,
    };
    for (problem, detail) in [
        (Problem::StorageAway, away),
        (Problem::BackupOld, old),
        (Problem::DiskFull, full(space(main).await.unwrap_or_default())),
        (Problem::BackupDiskFull, backup_disk),
        (Problem::LimitReached, limit),
    ] {
        note_or_log(&main.pool, problem, detail.as_deref()).await;
    }
    match mail_due(main).await {
        Ok(0) => {}
        Ok(sent) => tracing::info!(problems = sent, "the owner was mailed about the server"),
        Err(err) => tracing::warn!(error = ?err, "the owner could not be mailed about the server"),
    }
}

/// What is wrong and was not mailed within a day, with the word about each.
pub(crate) async fn due(pool: &Tables) -> Result<Vec<(Problem, String)>, sqlx::Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT kind, detail FROM server_warnings
        WHERE present AND (mailed_at IS NULL OR mailed_at < NOW() - INTERVAL '1 day')
        ORDER BY since, kind
        "#,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter_map(|(kind, detail)| Some((Problem::of(&kind)?, detail))).collect())
}

/// The subject and the text of the mail.
pub(crate) fn letter(due: &[(Problem, String)]) -> (&'static str, String) {
    let mut text = "Hello,\n\nyour OpsDesk Drive server has something to tell you:\n\n".to_string();
    for (problem, detail) in due {
        text.push_str("- ");
        text.push_str(problem.text());
        if !detail.is_empty() {
            text.push(' ');
            text.push_str(detail);
        }
        text.push('\n');
    }
    text.push_str("\nAs long as it lasts, you get this once a day at most. The apps show it too.\n");
    ("Your OpsDesk Drive server needs you", text)
}

/// Mails the owner what is due, and says how many problems that were. Without email set up there is only the
/// line in the apps.
pub(crate) async fn mail_due(main: &AppState) -> Result<usize, AppError> {
    let Some(to) = mail::warnings_go_to(&main.pool).await? else { return Ok(0) };
    let due = due(&main.pool).await?;
    if due.is_empty() {
        return Ok(0);
    }
    let (subject, text) = letter(&due);
    let kinds: Vec<&str> = due.iter().map(|(problem, _)| problem.kind()).collect();
    let sent = mail::send(main, &to, subject, text).await;
    // A mail server that does not take it is asked again in an hour, not every few minutes.
    sqlx::query(
        r#"
        UPDATE server_warnings
        SET mailed_at = CASE WHEN $2 THEN NOW() ELSE NOW() - INTERVAL '23 hours' END
        WHERE kind = ANY($1)
        "#,
    )
    .bind(&kinds)
    .bind(sent.is_ok())
    .execute(&main.pool)
    .await?;
    sent.map(|()| kinds.len())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn a_disk_is_nearly_full_with_little_left() {
        assert!(!nearly_full(100 * GIB, 1000 * GIB));
        assert!(nearly_full(49 * GIB, 1000 * GIB), "less than a twentieth");
        assert!(!nearly_full(50 * GIB, 1000 * GIB));
        assert!(nearly_full(GIB - 1, 10 * GIB), "less than 1 GiB, though more than a twentieth");
        assert!(!nearly_full(GIB, 10 * GIB));
        assert!(nearly_full(0, GIB));
        // A system that does not say how large the disk is.
        assert!(!nearly_full(0, 0));
    }

    #[test]
    fn somebody_is_at_their_limit_with_a_hundredth_left() {
        assert!(!at_limit(u64::MAX, None), "no limit");
        assert!(!at_limit(0, Some(100 * GIB)));
        assert!(!at_limit(98 * GIB, Some(100 * GIB)));
        assert!(at_limit(99 * GIB, Some(100 * GIB)));
        assert!(at_limit(100 * GIB, Some(100 * GIB)));
        // More than the limit, after the admin made it smaller.
        assert!(at_limit(200 * GIB, Some(100 * GIB)));
        assert!(at_limit(0, Some(0)));
    }

    #[test]
    fn a_backup_is_old_after_two_days() {
        let now = Utc::now();
        let hour = Duration::from_secs(60 * 60);
        let made = |hours: i64| Some(now - chrono::Duration::hours(hours));
        assert!(!backup_is_old(made(0), now, hour * 100));
        assert!(!backup_is_old(made(47), now, hour * 100));
        assert!(backup_is_old(made(49), now, hour * 100));
        // One from a clock that was wrong is not old.
        assert!(!backup_is_old(made(-5), now, hour * 100));
        // Without any, the server gets an hour to make its first.
        assert!(!backup_is_old(None, now, Duration::from_secs(60)));
        assert!(backup_is_old(None, now, hour * 2));
    }

    #[test]
    fn the_mail_says_each_problem_in_a_line() {
        let (subject, text) = letter(&[
            (Problem::BackupFailed, "The server says: the disk is not connected".to_string()),
            (Problem::LimitReached, String::new()),
        ]);
        assert!(!subject.is_empty());
        assert!(text.contains("- The last backup of the server did not work. The server says: the disk is not connected\n"));
        assert!(text.contains("- Somebody has reached their storage limit.\n"));
        assert!(text.contains("once a day"));
        for problem in Problem::ALL {
            assert_eq!(Problem::of(problem.kind()), Some(problem));
            assert!(problem.text().ends_with('.'));
        }
        assert_eq!(Problem::of("something else"), None);
    }

    fn state(pool: Tables) -> AppState {
        AppState { pool, blobs: crate::BlobStore::new(std::env::temp_dir(), 1), api_token: "token".to_string() }
    }

    async fn kinds(pool: &Tables) -> Vec<String> {
        present(pool).await.unwrap().into_iter().map(|warning| warning.kind).collect()
    }

    async fn due_kinds(pool: &Tables) -> Vec<&'static str> {
        due(pool).await.unwrap().into_iter().map(|(problem, _)| problem.kind()).collect()
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn a_problem_is_shown_while_it_lasts_and_mailed_once_a_day(pool: PgPool) {
        let pool = Tables::from(pool);
        assert!(kinds(&pool).await.is_empty() && due_kinds(&pool).await.is_empty());
        // Gone before it was ever there.
        note(&pool, Problem::DiskFull, None).await.unwrap();
        assert!(kinds(&pool).await.is_empty());

        note(&pool, Problem::BackupFailed, Some("The server says: no disk")).await.unwrap();
        note(&pool, Problem::DiskFull, Some(&"x".repeat(1000))).await.unwrap();
        assert_eq!(kinds(&pool).await, ["backup_failed", "disk_full"]);
        let shown = present(&pool).await.unwrap();
        assert_eq!(shown[0].text, "The last backup of the server did not work.");
        let all = due(&pool).await.unwrap();
        assert_eq!(all[0], (Problem::BackupFailed, "The server says: no disk".to_string()));
        assert_eq!(all[1].1.len(), 300);

        let mailed = |kind: &'static str, ago: &'static str| {
            let set = format!("UPDATE server_warnings SET mailed_at = NOW() - INTERVAL '{ago}' WHERE kind = $1");
            let pool = pool.clone();
            async move { sqlx::query(sqlx::AssertSqlSafe(set)).bind(kind).execute(&pool).await.unwrap() }
        };
        // Mailed a moment ago: not again today, however often it is seen.
        mailed("backup_failed", "1 minute").await;
        note(&pool, Problem::BackupFailed, Some("The server says: still no disk")).await.unwrap();
        assert_eq!(due_kinds(&pool).await, ["disk_full"]);
        mailed("backup_failed", "23 hours").await;
        assert_eq!(due_kinds(&pool).await, ["disk_full"]);
        mailed("backup_failed", "25 hours").await;
        assert_eq!(due_kinds(&pool).await, ["backup_failed", "disk_full"]);

        // One that goes and comes back within the day is shown again, and not mailed again.
        mailed("backup_failed", "2 hours").await;
        note(&pool, Problem::BackupFailed, None).await.unwrap();
        assert_eq!(kinds(&pool).await, ["disk_full"]);
        assert_eq!(due_kinds(&pool).await, ["disk_full"]);
        note(&pool, Problem::BackupFailed, Some("")).await.unwrap();
        assert_eq!(kinds(&pool).await, ["disk_full", "backup_failed"], "the oldest first");
        assert_eq!(due_kinds(&pool).await, ["disk_full"]);

        // A kind from a newer server, after going back to this one, is left alone.
        sqlx::query("INSERT INTO server_warnings (kind) VALUES ('from_the_future')").execute(&pool).await.unwrap();
        assert_eq!(kinds(&pool).await.len(), 2);
        assert_eq!(due_kinds(&pool).await, ["disk_full"]);
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn without_email_there_is_only_the_line_and_a_mail_that_fails_waits_an_hour(pool: PgPool) {
        let pool = Tables::from(pool);
        let main = state(pool.clone());
        note(&pool, Problem::LimitReached, Some("One person.")).await.unwrap();
        assert_eq!(mail_due(&main).await.unwrap(), 0);
        assert_eq!(due_kinds(&pool).await, ["limit_reached"], "nothing was marked as mailed");
        assert_eq!(warnings_go_to(&pool).await, None);

        // A mail server that is not there.
        let settings = |warn_to: Option<&str>| {
            let pool = pool.clone();
            let warn_to = warn_to.map(str::to_string);
            async move {
                sqlx::query("DELETE FROM mail_settings").execute(&pool).await.unwrap();
                sqlx::query(
                    "INSERT INTO mail_settings (host, port, security, sender, warn_to) VALUES ('127.0.0.1', 1, 'tls', $1, $2)",
                )
                .bind("Our drive <drive@example.com>")
                .bind(warn_to)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        settings(None).await;
        assert_eq!(warnings_go_to(&pool).await.as_deref(), Some("Our drive <drive@example.com>"));
        settings(Some("me@example.com")).await;
        assert_eq!(warnings_go_to(&pool).await.as_deref(), Some("me@example.com"));
        assert!(mail_due(&main).await.is_err());
        assert!(due_kinds(&pool).await.is_empty(), "not tried again right away");
        assert_eq!(kinds(&pool).await, ["limit_reached"], "the line stays");
        sqlx::query("UPDATE server_warnings SET mailed_at = mailed_at - INTERVAL '61 minutes'").execute(&pool).await.unwrap();
        assert_eq!(due_kinds(&pool).await, ["limit_reached"]);

        // Nothing wrong, nothing sent, with or without email.
        note(&pool, Problem::LimitReached, None).await.unwrap();
        assert_eq!(mail_due(&main).await.unwrap(), 0);
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn an_update_that_failed_is_told_until_one_works(pool: PgPool) {
        let pool = Tables::from(pool);
        assert!(!update_failed(&present(&pool).await.unwrap()));
        note_update(&pool, Some("v1.2.0 did not work here, so v1.1.9 runs as before.")).await.unwrap();
        let shown = present(&pool).await.unwrap();
        assert!(update_failed(&shown));
        assert_eq!(shown[0].text, "The server could not update itself.");
        let (_, text) = letter(&due(&pool).await.unwrap());
        assert!(text.contains("- The server could not update itself. v1.2.0 did not work here, so v1.1.9 runs as before.\n"));
        note_update(&pool, None).await.unwrap();
        assert!(!update_failed(&present(&pool).await.unwrap()));
        assert!(due_kinds(&pool).await.is_empty());
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn a_backup_that_is_being_made_is_seen(pool: PgPool) {
        let pool = Tables::from(pool);
        assert!(!backup_is_running(&pool).await);
        let mut backup = pool.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock($1)").bind(BACKUP_LOCK_KEY).execute(&mut *backup).await.unwrap();
        assert!(backup_is_running(&pool).await);
        sqlx::query("SELECT pg_advisory_unlock($1)").bind(BACKUP_LOCK_KEY).execute(&mut *backup).await.unwrap();
        assert!(!backup_is_running(&pool).await);
    }

    async fn warnings_go_to(pool: &Tables) -> Option<String> {
        mail::warnings_go_to(pool).await.unwrap()
    }
}
