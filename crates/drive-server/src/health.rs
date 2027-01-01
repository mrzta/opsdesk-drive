//! How the server is doing, for the admin console. The server decides itself what is good and what is not, so
//! that the console, the warnings and the mail never say different things.

use std::{path::Path, time::{Duration, Instant}};

use axum::{extract::State, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    backup,
    copies::LOST_AFTER,
    error::AppError,
    events::{self, Event},
    limits,
    machine::{processors, Tested},
    mail,
    people::People,
    storage::{run_blocking, S3},
    usage::{disk, space, UPDATES_ITSELF, VERSION},
    warnings::{self, nearly_full, size, Problem},
    tables::Tables,
};

/// Names of rows in `server_jobs`.
pub(crate) const CLEAN_UP: &str = "clean_up";
pub(crate) const BACKUP: &str = "backup";

const TRAFFIC_STEP_SECS: u64 = 300;
/// A part that does not answer in this time must not keep the others from being seen.
const PATIENCE: Duration = Duration::from_secs(4);
/// Wrong passwords on one day that look like somebody is guessing.
const MANY_WRONG: i64 = 100;
/// Before the rest of what is said about the storage would be late too.
const S3_ANSWERS_WITHIN: Duration = Duration::from_secs(3);
const SLOW_DATABASE_MS: f64 = 100.0;
const SLOW_DISK_MS: f64 = 1000.0;
/// A standby that is further behind than this would lose something if it had to take over.
const BEHIND_SECONDS: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Health {
    Off,
    Good,
    Attention,
    Trouble,
}

use Health::{Attention, Good, Off, Trouble};

#[derive(Debug, Serialize)]
struct Check {
    id: &'static str,
    state: Health,
    title: &'static str,
    detail: String,
}

impl Check {
    fn new(id: &'static str, title: &'static str, state: Health, detail: impl Into<String>) -> Self {
        Self { id, state, title, detail: detail.into() }
    }

    fn unknown(id: &'static str, title: &'static str) -> Self {
        Self::new(id, title, Attention, "This could not be found out right now.")
    }
}

/// What a copy of the server says about itself every few seconds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Report {
    pub processors: Option<u64>,
    pub load: Option<f64>,
    pub memory_free_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub own_memory_bytes: Option<u64>,
    pub requests_now: Option<u64>,
    pub devices_waiting: Option<u64>,
    pub database_connections: Option<u64>,
    /// `None` until it was tried out.
    pub machine: Option<Tested>,
    /// Requests of the last minutes. Only to find out the share of each copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requests_lately: Option<u64>,
}

/// What Linux says about the machine.
#[derive(Default)]
pub(crate) struct Machine {
    pub memory_free: Option<u64>,
    pub memory_total: Option<u64>,
    pub load: Option<f64>,
    /// Of the server program.
    pub own_memory: Option<u64>,
}

impl Machine {
    pub(crate) fn look() -> Self {
        let read = |path| std::fs::read_to_string(path).unwrap_or_default();
        Self::parse(&read("/proc/meminfo"), &read("/proc/loadavg"), &read("/proc/self/status"))
    }

    fn parse(memory: &str, load: &str, own: &str) -> Self {
        let value = |text: &str, name: &str| -> Option<u64> {
            let line = text.lines().find_map(|line| line.strip_prefix(name))?;
            Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
        };
        Self {
            memory_free: value(memory, "MemAvailable:"),
            memory_total: value(memory, "MemTotal:"),
            load: load.split_whitespace().nth(1).and_then(|load| load.parse().ok()),
            own_memory: value(own, "VmRSS:"),
        }
    }
}

impl From<Machine> for Report {
    fn from(machine: Machine) -> Self {
        Self {
            processors: Some(processors()),
            load: machine.load,
            memory_free_bytes: machine.memory_free,
            memory_total_bytes: machine.memory_total,
            own_memory_bytes: machine.own_memory,
            ..Self::default()
        }
    }
}

/// How work in the background went the last time.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Job {
    pub seconds: f64,
    pub amount: u64,
    pub missing: u64,
    pub error: Option<String>,
}

impl Job {
    pub(crate) async fn note_or_log(&self, pool: &Tables, kind: &str) {
        let noted = sqlx::query(
            r#"
            INSERT INTO server_jobs (kind, seconds, amount, missing, error) VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (kind) DO UPDATE SET at = NOW(), seconds = EXCLUDED.seconds, amount = EXCLUDED.amount,
                missing = EXCLUDED.missing, error = EXCLUDED.error
            "#,
        )
        .bind(kind)
        .bind(self.seconds)
        .bind(i64::try_from(self.amount).unwrap_or(i64::MAX))
        .bind(i64::try_from(self.missing).unwrap_or(i64::MAX))
        .bind(self.error.as_deref().map(|error| error.chars().take(300).collect::<String>()))
        .execute(pool)
        .await;
        if let Err(err) = noted {
            tracing::warn!(error = %err, kind, "how this went was not written down");
        }
    }
}

pub(crate) async fn forget_old_traffic(pool: &Tables) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM server_traffic WHERE at < NOW() - INTERVAL '25 hours'").execute(pool).await.map(drop)
}

#[derive(Debug, FromRow)]
struct JobRow {
    at: DateTime<Utc>,
    seconds: f64,
    amount: i64,
    missing: i64,
    error: Option<String>,
}

async fn job(pool: &Tables, kind: &str) -> Result<Option<JobRow>, sqlx::Error> {
    sqlx::query_as("SELECT at, seconds, amount, missing, error FROM server_jobs WHERE kind = $1")
        .bind(kind)
        .fetch_optional(pool)
        .await
}

#[derive(Debug, Serialize)]
struct CopyOfServer {
    id: Uuid,
    name: String,
    state: Health,
    version: Option<String>,
    started_at: i64,
    seen_at: i64,
    answered_this: bool,
    on_duty: bool,
    /// Of the requests of the last minutes. `None` with only one copy.
    share_percent: Option<f64>,
    #[serde(flatten)]
    report: Report,
}

#[derive(Debug, Default, Serialize)]
struct Database {
    version: Option<String>,
    started_at: Option<i64>,
    size_bytes: Option<i64>,
    answer_ms: Option<f64>,
    connections: Option<i64>,
    connections_max: Option<i64>,
    from_memory_percent: Option<f64>,
    longest_query_seconds: Option<f64>,
    tables: Vec<Table>,
    standbys: Vec<Standby>,
}

#[derive(Debug, Serialize, FromRow)]
struct Table {
    name: String,
    size_bytes: i64,
    rows: i64,
}

#[derive(Debug, Serialize, FromRow)]
struct Standby {
    name: String,
    in_step: bool,
    behind_bytes: Option<i64>,
    behind_seconds: Option<f64>,
}

#[derive(Debug, Default, Serialize)]
struct Storage {
    kind: &'static str,
    free_bytes: Option<u64>,
    total_bytes: Option<u64>,
    used_bytes: Option<u64>,
    write_ms: Option<f64>,
    /// S3 storage that does not answer, or says no.
    #[serde(skip)]
    away: bool,
    cleaned_at: Option<i64>,
    cleaned_bytes: Option<i64>,
    cleaning_failed: bool,
}

#[derive(Debug, Default, Serialize)]
struct Backup {
    on: bool,
    running: bool,
    last_at: Option<i64>,
    last_seconds: Option<f64>,
    copies_kept: Option<u64>,
    oldest_at: Option<i64>,
    missing_pieces: Option<i64>,
    free_bytes: Option<u64>,
    total_bytes: Option<u64>,
    last_error: Option<String>,
    /// On the same S3 server as the files.
    beside_the_files: bool,
}

#[derive(Debug, Serialize)]
struct Updates {
    version: Option<String>,
    by_itself: bool,
    failed: bool,
}

#[derive(Debug, Default, Serialize)]
struct SignIns {
    devices: Option<i64>,
    wrong_last_day: Option<i64>,
    waiting_addresses: Option<i64>,
}

#[derive(Debug, Serialize)]
struct Traffic {
    step_seconds: u64,
    points: Vec<Point>,
}

#[derive(Debug, Serialize, FromRow)]
struct Point {
    #[serde(serialize_with = "chrono::serde::ts_milliseconds::serialize")]
    at: DateTime<Utc>,
    requests: i64,
    failed: i64,
    slowest_ms: f64,
    average_ms: Option<f64>,
    uploaded_bytes: i64,
    downloaded_bytes: i64,
}

#[derive(Debug, Serialize, FromRow)]
struct Present {
    kind: String,
    #[sqlx(default)]
    text: String,
    detail: String,
    #[serde(serialize_with = "chrono::serde::ts_milliseconds::serialize")]
    since: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ServerHealth {
    checked_at: i64,
    state: Health,
    checks: Vec<Check>,
    copies: Vec<CopyOfServer>,
    database: Database,
    storage: Storage,
    backup: Backup,
    updates: Updates,
    sign_ins: SignIns,
    traffic: Traffic,
    problems: Vec<Present>,
    events: Vec<Event>,
}

/// What `look` finds, or `None` if it fails or takes too long.
async fn patiently<T, E: std::fmt::Display>(
    what: &str,
    look: impl Future<Output = Result<T, E>>,
) -> Option<T> {
    match tokio::time::timeout(PATIENCE, look).await {
        Ok(Ok(found)) => Some(found),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, what, "the health of the server is not known completely");
            None
        }
        Err(_) => {
            tracing::warn!(what, "the health of the server is not known completely, as this takes too long");
            None
        }
    }
}

/// `GET /api/v1/server/health` — everything about how the server is doing.
pub(crate) async fn server_health(State(people): State<People>) -> Result<Json<ServerHealth>, AppError> {
    people.save_counts().await;
    let pool = &people.main().pool;
    let (copies, database, storage, backup, sign_ins, points, problems, events, mail_ready) = tokio::join!(
        patiently("copies", copies(&people)),
        patiently("database", database(pool)),
        patiently("storage", storage(&people)),
        patiently("backup", backup_of(&people)),
        patiently("sign-ins", sign_ins(&people)),
        patiently("traffic", points(pool)),
        patiently("problems", problems(pool)),
        patiently("events", events::lately(pool)),
        patiently("mail", mail::is_set_up(pool)),
    );
    let problems = problems.unwrap_or_default();
    let updates = Updates {
        version: VERSION.clone(),
        by_itself: *UPDATES_ITSELF,
        failed: problems.iter().any(|problem| problem.kind == Problem::UpdateFailed.kind()),
    };
    let checks = vec![
        copies.as_deref().map_or_else(|| Check::unknown("copies", "Server"), check_copies),
        database.as_ref().map_or_else(|| Check::unknown("database", "Database"), check_database),
        storage.as_ref().map_or_else(|| Check::unknown("storage", "Storage"), check_storage),
        backup.as_ref().map_or_else(|| Check::unknown("backup", "Backup"), check_backup),
        check_updates(&updates),
        sign_ins.as_ref().map_or_else(|| Check::unknown("sign_ins", "Sign-ins"), check_sign_ins),
        points.as_deref().map_or_else(
            || Check::unknown("requests", "Requests"),
            |points| check_requests(points, Utc::now()),
        ),
        match mail_ready {
            Some(true) => Check::new("mail", "Email", Good, "Warnings go out by email."),
            Some(false) => Check::new("mail", "Email", Off, "Not set up. Warnings only show in your apps."),
            None => Check::unknown("mail", "Email"),
        },
    ];
    Ok(Json(ServerHealth {
        checked_at: Utc::now().timestamp_millis(),
        state: overall(&checks),
        checks,
        copies: copies.unwrap_or_default(),
        database: database.unwrap_or_default(),
        storage: storage.unwrap_or_default(),
        backup: backup.unwrap_or_default(),
        updates,
        sign_ins: sign_ins.unwrap_or_default(),
        traffic: Traffic { step_seconds: TRAFFIC_STEP_SECS, points: points.unwrap_or_default() },
        problems,
        events: events.unwrap_or_default(),
    }))
}

/// The worst of all. Something that is not set up is fine, except for backups.
fn overall(checks: &[Check]) -> Health {
    checks
        .iter()
        .map(|check| match check.state {
            Off if check.id == "backup" => Attention,
            Off => Good,
            state => state,
        })
        .max()
        .unwrap_or(Good)
}

async fn copies(people: &People) -> Result<Vec<CopyOfServer>, sqlx::Error> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        name: String,
        version: Option<String>,
        started_at: DateTime<Utc>,
        seen_at: DateTime<Utc>,
        silent_seconds: f64,
        on_duty: bool,
        report: sqlx::types::Json<Report>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        r#"
        SELECT id, name, version, started_at, seen_at, on_duty, report,
               EXTRACT(EPOCH FROM NOW() - seen_at)::FLOAT8 AS silent_seconds
        FROM server_copies ORDER BY name, started_at
        "#,
    )
    .fetch_all(&people.main().pool)
    .await?;
    let mut copies: Vec<CopyOfServer> = rows.into_iter().map(|row| {
        let answered_this = row.id == people.id();
        // It knows best itself how it is doing right now.
        let report = if answered_this { people.report() } else { row.report.0 };
        let lost = !answered_this && row.silent_seconds > LOST_AFTER.as_secs_f64();
        CopyOfServer {
            id: row.id,
            name: row.name,
            state: if lost { Trouble } else { strain(&report).map_or(Good, |_| Attention) },
            version: row.version,
            started_at: row.started_at.timestamp_millis(),
            seen_at: if answered_this { Utc::now() } else { row.seen_at }.timestamp_millis(),
            answered_this,
            on_duty: row.on_duty && !lost,
            share_percent: None,
            report,
        }
    }).collect();
    share_out(&mut copies);
    Ok(copies)
}

/// Fills in how much of the work each copy does.
fn share_out(copies: &mut [CopyOfServer]) {
    let several = copies.len() > 1;
    let lately: Vec<u64> = copies
        .iter_mut()
        .map(|copy| copy.report.requests_lately.take().filter(|_| copy.state != Trouble).unwrap_or(0))
        .collect();
    let all: u64 = lately.iter().sum();
    if several && all > 0 {
        for (copy, requests) in copies.iter_mut().zip(lately) {
            copy.share_percent = Some((1000.0 * requests as f64 / all as f64).round() / 10.0);
        }
    }
}

/// What a machine has too little of.
fn strain(report: &Report) -> Option<&'static str> {
    let short = |free: u64, total: u64| free < total / 20;
    if report.memory_free_bytes.zip(report.memory_total_bytes).is_some_and(|(free, total)| short(free, total)) {
        return Some("memory");
    }
    let busy = |load: f64, processors: u64| load > processors as f64 * 2.0;
    if report.load.zip(report.processors).is_some_and(|(load, processors)| busy(load, processors)) {
        return Some("processor time");
    }
    None
}

fn check_copies(copies: &[CopyOfServer]) -> Check {
    let new = |state, detail: String| Check::new("copies", "Server", state, detail);
    let all = copies.len();
    let lost = copies.iter().filter(|copy| copy.state == Trouble).count();
    if lost > 0 {
        let running = all - lost;
        return new(Trouble, format!("{lost} of {all} copies cannot be reached. {running} still running."));
    }
    if let Some((copy, what)) = copies.iter().find_map(|copy| Some((copy, strain(&copy.report)?))) {
        return new(Attention, match all {
            1 => format!("The machine is short of {what}."),
            _ => format!("The machine of {} is short of {what}.", copy.name),
        });
    }
    if copies.iter().any(|copy| copy.version != copies[0].version) {
        return new(Attention, "The copies have different versions, as during an update.".to_string());
    }
    new(Good, match all {
        0 | 1 => "It is running.".to_string(),
        _ => format!("All {all} copies are running."),
    })
}

async fn database(pool: &Tables) -> Result<Database, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let asked = Instant::now();
    sqlx::query("SELECT 1").execute(&mut *conn).await?;
    let answer_ms = asked.elapsed().as_secs_f64() * 1000.0;

    #[derive(FromRow)]
    struct Row {
        version: String,
        started_at: DateTime<Utc>,
        size_bytes: i64,
        connections: i64,
        connections_max: i64,
        from_memory_percent: Option<f64>,
        longest_query_seconds: Option<f64>,
    }
    let row: Row = sqlx::query_as(
        r#"
        SELECT split_part(current_setting('server_version'), ' ', 1) AS version,
               pg_postmaster_start_time() AS started_at,
               pg_database_size(current_database()) AS size_bytes,
               (SELECT COUNT(*) FROM pg_stat_activity WHERE backend_type = 'client backend') AS connections,
               current_setting('max_connections')::BIGINT AS connections_max,
               (SELECT (100.0 * blks_hit / NULLIF(blks_hit + blks_read, 0))::FLOAT8
                FROM pg_stat_database WHERE datname = current_database()) AS from_memory_percent,
               (SELECT EXTRACT(EPOCH FROM MAX(clock_timestamp() - query_start))::FLOAT8 FROM pg_stat_activity
                WHERE state = 'active' AND datname = current_database() AND backend_type = 'client backend'
                  AND pid <> pg_backend_pid()) AS longest_query_seconds
        "#,
    )
    .fetch_one(&mut *conn)
    .await?;
    let tables = sqlx::query_as(
        r#"
        SELECT relname::TEXT AS name, SUM(pg_total_relation_size(c.oid))::BIGINT AS size_bytes,
               SUM(GREATEST(reltuples, 0))::BIGINT AS rows
        FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE relkind = 'r' AND (nspname = 'public' OR nspname LIKE 'person\_%')
        GROUP BY relname HAVING SUM(pg_total_relation_size(c.oid)) IS NOT NULL
        ORDER BY size_bytes DESC, name LIMIT 8
        "#,
    )
    .fetch_all(&mut *conn)
    .await?;
    // Without the right to see it, there are rows without a name.
    let standbys = sqlx::query_as(
        r#"
        SELECT application_name AS name, sync_state IN ('sync', 'quorum') AS in_step,
               pg_wal_lsn_diff(pg_current_wal_lsn(), replay_lsn)::BIGINT AS behind_bytes,
               EXTRACT(EPOCH FROM replay_lag)::FLOAT8 AS behind_seconds
        FROM pg_stat_replication WHERE state IS NOT NULL ORDER BY application_name
        "#,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(Database {
        version: Some(row.version),
        started_at: Some(row.started_at.timestamp_millis()),
        size_bytes: Some(row.size_bytes),
        answer_ms: Some(answer_ms),
        connections: Some(row.connections),
        connections_max: Some(row.connections_max),
        from_memory_percent: row.from_memory_percent,
        longest_query_seconds: row.longest_query_seconds,
        tables,
        standbys,
    })
}

fn check_database(database: &Database) -> Check {
    let new = |state, detail: String| Check::new("database", "Database", state, detail);
    let behind = |standby: &&Standby| standby.behind_seconds.is_some_and(|seconds| seconds > BEHIND_SECONDS);
    if let Some(standby) = database.standbys.iter().find(behind) {
        let minutes = (standby.behind_seconds.unwrap_or_default() / 60.0).ceil();
        return new(Attention, format!("Its standby {} is {minutes} minutes behind.", standby.name));
    }
    if let Some((used, most)) = database.connections.zip(database.connections_max)
        && used * 10 > most * 9
    {
        return new(Attention, format!("{used} of {most} connections are in use."));
    }
    match database.answer_ms {
        Some(ms) if ms > SLOW_DATABASE_MS => new(Attention, format!("It answers slowly, in {ms:.0} ms.")),
        Some(ms) => new(Good, format!("Answers in {ms:.1} ms.")),
        None => Check::unknown("database", "Database"),
    }
}

async fn storage(people: &People) -> Result<Storage, AppError> {
    let main = people.main();
    let write_ms = match main.blobs.s3() {
        Some(pieces) => match tokio::time::timeout(S3_ANSWERS_WITHIN, pieces.time_to_write()).await {
            Ok(Ok(ms)) => Some(ms),
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "the S3 storage does not work");
                None
            }
            Err(_) => None,
        },
        None => {
            let dir = main.blobs.dir().join("tmp");
            Some(run_blocking(move || time_to_write(&dir)).await?)
        }
    };
    let cleaned = job(&main.pool, CLEAN_UP).await?;
    let (free, total) = known(space(main).await?);
    Ok(Storage {
        kind: main.blobs.room().kind(),
        away: write_ms.is_none(),
        free_bytes: free,
        total_bytes: total,
        used_bytes: Some(people.used_by_all().await?),
        write_ms,
        cleaned_at: cleaned.as_ref().map(|job| job.at.timestamp_millis()),
        cleaned_bytes: cleaned.as_ref().map(|job| job.amount),
        cleaning_failed: cleaned.is_some_and(|job| job.error.is_some()),
    })
}

/// A disk that does not say how large it is, says nothing about what is free either.
fn known((free, total): (u64, u64)) -> (Option<u64>, Option<u64>) {
    if total == 0 { (None, None) } else { (Some(free), Some(total)) }
}

/// How long a small file takes until it is safe on the disk.
fn time_to_write(dir: &Path) -> std::io::Result<f64> {
    use std::io::Write;
    let path = dir.join(format!("{}.tmp", Uuid::new_v4().simple()));
    let started = Instant::now();
    let written = std::fs::File::create(&path).and_then(|mut file| {
        file.write_all(&[0; 4096])?;
        file.sync_data()
    });
    let took = started.elapsed();
    let _ = std::fs::remove_file(&path);
    written.map(|()| took.as_secs_f64() * 1000.0)
}

fn check_storage(storage: &Storage) -> Check {
    let new = |state, detail: String| Check::new("storage", "Storage", state, detail);
    let space = storage.free_bytes.zip(storage.total_bytes);
    let text = match space {
        Some((free, total)) => format!("{} of {} are free.", size(free), size(total)),
        None => "It works.".to_string(),
    };
    if storage.away {
        return new(Trouble, "The S3 storage does not work. Files can neither be opened nor stored.".to_string());
    }
    if space.is_some_and(|(free, total)| nearly_full(free, total)) {
        return new(Trouble, text);
    }
    if storage.cleaning_failed {
        return new(Attention, "The last clean-up did not work.".to_string());
    }
    if storage.write_ms.is_some_and(|ms| ms > SLOW_DISK_MS) {
        return new(Attention, match storage.kind {
            S3 => "The S3 storage is very slow.".to_string(),
            _ => "The disk is very slow.".to_string(),
        });
    }
    new(if space.is_some_and(|(free, total)| free < total / 10) { Attention } else { Good }, text)
}

async fn backup_of(people: &People) -> Result<Backup, AppError> {
    let main = people.main();
    let Some(dir) = main.blobs.backups() else { return Ok(Backup::default()) };
    let made = backup::times(dir).await;
    let last_at = backup::last_backup_of_everybody(&main.pool, dir).await;
    let last = job(&main.pool, BACKUP).await?;
    // A disk that is not connected is what the last error says. A bucket does not say how much room it has.
    let (free, total) = match dir.disk().map(Path::to_path_buf) {
        Some(place) => known(run_blocking(move || disk(&place)).await.unwrap_or_default()),
        None => (None, None),
    };
    Ok(Backup {
        on: true,
        beside_the_files: dir.is_beside(&main.blobs),
        running: warnings::backup_is_running(&main.pool).await,
        last_at: last_at.map(|at| at.timestamp_millis()),
        last_seconds: last.as_ref().filter(|job| job.error.is_none()).map(|job| job.seconds),
        copies_kept: Some(made.len() as u64),
        oldest_at: made.first().map(DateTime::timestamp_millis),
        missing_pieces: last.as_ref().map(|job| job.missing),
        free_bytes: free,
        total_bytes: total,
        last_error: last.and_then(|job| job.error),
    })
}

fn check_backup(backup: &Backup) -> Check {
    let new = |state, detail: String| Check::new("backup", "Backup", state, detail);
    if !backup.on {
        return new(Off, "There is none. If the disk breaks, everybody's files are gone.".to_string());
    }
    if backup.last_error.is_some() {
        return new(Trouble, "The last one did not work.".to_string());
    }
    if let Some(missing) = backup.missing_pieces.filter(|missing| *missing > 0) {
        return new(Trouble, format!("The server itself is missing {missing} file pieces."));
    }
    if backup.running {
        return new(Good, "One is being made right now.".to_string());
    }
    let Some(last) = backup.last_at.and_then(DateTime::from_timestamp_millis) else {
        return new(Attention, "There is none yet, or not of everybody.".to_string());
    };
    let made = format!("The newest is from {}.", last.format("%Y-%m-%d at %H:%M UTC"));
    if warnings::backup_is_old(Some(last), Utc::now(), Duration::ZERO) {
        return new(Trouble, made);
    }
    if backup.free_bytes.zip(backup.total_bytes).is_some_and(|(free, total)| nearly_full(free, total)) {
        return new(Attention, "Its disk is nearly full.".to_string());
    }
    if backup.beside_the_files {
        return new(Attention, "It is on the same S3 server as the files. If that breaks, both are gone.".to_string());
    }
    new(Good, made)
}

fn check_updates(updates: &Updates) -> Check {
    let new = |state, detail: String| Check::new("updates", "Updates", state, detail);
    if updates.failed {
        return new(Attention, "The server could not update itself. It still runs the version before.".to_string());
    }
    match (&updates.version, updates.by_itself) {
        (Some(version), true) => new(Good, format!("{version} installs newer versions by itself.")),
        (Some(version), false) => new(Good, format!("{version} is installed. Newer ones are installed by hand.")),
        (None, _) => new(Good, "Installed by hand.".to_string()),
    }
}

async fn sign_ins(people: &People) -> Result<SignIns, sqlx::Error> {
    let pool = &people.main().pool;
    let wrong: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(wrong_sign_ins), 0)::BIGINT FROM server_traffic WHERE at > NOW() - INTERVAL '1 day'",
    )
    .fetch_one(pool)
    .await?;
    Ok(SignIns {
        devices: Some(people.devices().await?),
        wrong_last_day: Some(wrong),
        waiting_addresses: Some(limits::waiting(pool).await?),
    })
}

fn check_sign_ins(sign_ins: &SignIns) -> Check {
    let new = |state, detail: String| Check::new("sign_ins", "Sign-ins", state, detail);
    match sign_ins.wrong_last_day.unwrap_or_default() {
        0 => new(Good, "No wrong passwords in the last 24 hours.".to_string()),
        1 => new(Good, "1 wrong password in the last 24 hours.".to_string()),
        many if many > MANY_WRONG => {
            new(Attention, format!("{many} wrong passwords in the last 24 hours. Somebody may be guessing."))
        }
        some => new(Good, format!("{some} wrong passwords in the last 24 hours.")),
    }
}

async fn points(pool: &Tables) -> Result<Vec<Point>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT at, requests, failed, slowest_ms, busy_ms / NULLIF(timed, 0) AS average_ms,
               uploaded_bytes, downloaded_bytes
        FROM server_traffic WHERE at > NOW() - INTERVAL '1 day' ORDER BY at
        "#,
    )
    .fetch_all(pool)
    .await
}

fn check_requests(points: &[Point], now: DateTime<Utc>) -> Check {
    let new = |state, detail: String| Check::new("requests", "Requests", state, detail);
    let lately = points.iter().filter(|point| now - point.at < chrono::Duration::hours(1));
    let (all, failed) = lately.fold((0, 0), |(all, failed), point| (all + point.requests, failed + point.failed));
    match failed {
        0 => new(Good, "None failed in the last hour.".to_string()),
        // As when the server or its database was started again. The apps try those once more.
        _ if failed * 1000 < all => new(Good, format!("{failed} of {all} failed in the last hour.")),
        // One in ten, and not just the only one there was.
        _ if failed >= 10 && failed * 10 >= all => {
            new(Trouble, format!("{failed} of {all} failed in the last hour."))
        }
        _ => new(Attention, format!("{failed} of {all} failed in the last hour.")),
    }
}

async fn problems(pool: &Tables) -> Result<Vec<Present>, sqlx::Error> {
    let mut all: Vec<Present> = sqlx::query_as(
        "SELECT kind, detail, since FROM server_warnings WHERE present ORDER BY since, kind",
    )
    .fetch_all(pool)
    .await?;
    all.retain_mut(|present| match Problem::of(&present.kind) {
        Some(problem) => {
            present.text = problem.text().to_string();
            true
        }
        None => false,
    });
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn the_machine_is_read() {
        let machine = Machine::parse(
            "MemTotal:        2021312 kB\nMemFree:  1 kB\nMemAvailable:    1000 kB\n",
            "0.10 0.25 0.30 1/200 300\n",
            "Name:\tdrive-server\nVmRSS:\t   20480 kB\n",
        );
        assert_eq!(machine.memory_total, Some(2021312 * 1024));
        assert_eq!(machine.memory_free, Some(1_024_000));
        assert_eq!(machine.load, Some(0.25));
        assert_eq!(machine.own_memory, Some(20480 * 1024));
        assert!(Machine::parse("", "", "").memory_total.is_none());
    }

    fn copy(state: Health, version: &str, report: Report) -> CopyOfServer {
        CopyOfServer {
            id: Uuid::nil(),
            name: "b".to_string(),
            state,
            version: Some(version.to_string()),
            started_at: 0,
            seen_at: 0,
            answered_this: false,
            on_duty: false,
            share_percent: None,
            report,
        }
    }

    #[test]
    fn each_copy_shows_its_share_of_the_requests() {
        let copy = |state, requests| copy(state, "v1", Report { requests_lately: Some(requests), ..Report::default() });
        let shares = |mut copies: Vec<CopyOfServer>| {
            share_out(&mut copies);
            assert!(copies.iter().all(|copy| copy.report.requests_lately.is_none()));
            copies.iter().map(|copy| copy.share_percent).collect::<Vec<_>>()
        };
        assert_eq!(shares(vec![copy(Good, 5)]), [None]);
        assert_eq!(shares(vec![copy(Good, 0), copy(Good, 0)]), [None, None]);
        assert_eq!(shares(vec![copy(Good, 2), copy(Good, 1), copy(Trouble, 9)]), [Some(66.7), Some(33.3), Some(0.0)]);
    }

    #[test]
    fn the_copies_are_judged_together() {
        let fine = || copy(Good, "v1", Report::default());
        let judge = |copies: &[CopyOfServer]| {
            let check = check_copies(copies);
            (check.state, check.detail)
        };
        assert_eq!(judge(&[fine()]), (Good, "It is running.".to_string()));
        assert_eq!(judge(&[fine(), fine(), fine()]), (Good, "All 3 copies are running.".to_string()));
        let (state, text) = judge(&[fine(), copy(Trouble, "v1", Report::default())]);
        assert_eq!((state, text.as_str()), (Trouble, "1 of 2 copies cannot be reached. 1 still running."));
        assert_eq!(judge(&[fine(), copy(Good, "v2", Report::default())]).0, Attention);
        let short = Report { memory_free_bytes: Some(GIB / 100), memory_total_bytes: Some(GIB), ..Report::default() };
        assert_eq!(judge(&[copy(Attention, "v1", short.clone())]).1, "The machine is short of memory.");
        assert_eq!(judge(&[fine(), copy(Attention, "v1", short)]).1, "The machine of b is short of memory.");
        let busy = |load| Report { load: Some(load), processors: Some(2), ..Report::default() };
        assert_eq!((strain(&busy(4.0)), strain(&busy(4.1))), (None, Some("processor time")));
    }

    #[test]
    fn what_is_off_does_not_count_but_for_backups() {
        let check = |id, state| Check::new(id, "", state, "");
        assert_eq!(overall(&[]), Good);
        assert_eq!(overall(&[check("mail", Off), check("storage", Good)]), Good);
        assert_eq!(overall(&[check("backup", Off), check("storage", Good)]), Attention);
        assert_eq!(overall(&[check("backup", Off), check("storage", Trouble)]), Trouble);
    }

    #[test]
    fn storage_and_database_are_judged() {
        let disk = |free: u64| Storage {
            free_bytes: Some(free * GIB),
            total_bytes: Some(1000 * GIB),
            write_ms: Some(2.0),
            ..Storage::default()
        };
        assert_eq!([500, 99, 49].map(|free| check_storage(&disk(free)).state), [Good, Attention, Trouble]);
        assert_eq!(check_storage(&Storage { write_ms: Some(5000.0), ..disk(500) }).state, Attention);
        let s3 = Storage { kind: S3, write_ms: Some(20.0), ..Storage::default() };
        assert_eq!(check_storage(&s3).detail, "It works.");
        assert_eq!(check_storage(&Storage { away: true, ..s3 }).state, Trouble);
        assert_eq!(check_storage(&Storage { cleaning_failed: true, ..disk(500) }).state, Attention);
        assert_eq!(check_storage(&Storage::default()).state, Good, "a disk that does not say its size");

        let database = |answer_ms, connections| Database {
            answer_ms: Some(answer_ms),
            connections: Some(connections),
            connections_max: Some(100),
            ..Database::default()
        };
        assert_eq!(check_database(&database(0.4, 90)).detail, "Answers in 0.4 ms.");
        assert_eq!(check_database(&database(0.4, 91)).state, Attention);
        assert_eq!(check_database(&database(200.0, 9)).state, Attention);
        let standby = |seconds| Standby {
            name: "db-2".to_string(),
            in_step: false,
            behind_bytes: None,
            behind_seconds: seconds,
        };
        let with = |seconds| Database { standbys: vec![standby(seconds)], ..database(0.4, 9) };
        assert_eq!([None, Some(3.0), Some(90.0)].map(|s| check_database(&with(s)).state), [Good, Good, Attention]);
        assert_eq!(check_database(&with(Some(90.0))).detail, "Its standby db-2 is 2 minutes behind.");
    }

    #[test]
    fn backups_are_judged() {
        let ago = |hours| Some((Utc::now() - chrono::Duration::hours(hours)).timestamp_millis());
        let made = |hours| Backup { on: true, last_at: ago(hours), missing_pieces: Some(0), ..Backup::default() };
        assert_eq!(check_backup(&Backup::default()).state, Off);
        assert_eq!([1, 47, 49].map(|hours| check_backup(&made(hours)).state), [Good, Good, Trouble]);
        assert_eq!(check_backup(&Backup { last_at: None, ..made(1) }).state, Attention);
        assert_eq!(check_backup(&Backup { last_error: Some("no disk".to_string()), ..made(1) }).state, Trouble);
        assert_eq!(check_backup(&Backup { missing_pieces: Some(2), ..made(1) }).state, Trouble);
        assert_eq!(check_backup(&Backup { running: true, ..made(49) }).state, Good);
        let full = Backup { free_bytes: Some(1), total_bytes: Some(100 * GIB), ..made(1) };
        assert_eq!(check_backup(&full).state, Attention);
        assert_eq!(check_backup(&Backup { beside_the_files: true, ..made(1) }).state, Attention);
    }

    #[test]
    fn failed_requests_and_wrong_passwords_are_judged() {
        let now = Utc::now();
        let point = |minutes, requests, failed| Point {
            at: now - chrono::Duration::minutes(minutes),
            requests,
            failed,
            slowest_ms: 0.0,
            average_ms: None,
            uploaded_bytes: 0,
            downloaded_bytes: 0,
        };
        let judge = |points: &[Point]| check_requests(points, now).state;
        assert_eq!(judge(&[]), Good);
        assert_eq!(judge(&[point(90, 100, 100), point(5, 100, 0)]), Good, "long ago");
        assert_eq!(judge(&[point(5, 1, 1)]), Attention);
        assert_eq!(judge(&[point(5, 1000, 20)]), Attention);
        assert_eq!([(1000, 1), (1001, 1)].map(|(all, failed)| judge(&[point(5, all, failed)])), [Attention, Good]);
        assert_eq!(judge(&[point(5, 50, 5), point(10, 50, 5)]), Trouble);
        let wrong = |many| check_sign_ins(&SignIns { wrong_last_day: Some(many), ..SignIns::default() }).state;
        assert_eq!([0, 1, 100, 101].map(wrong), [Good, Good, Good, Attention]);
    }
}
