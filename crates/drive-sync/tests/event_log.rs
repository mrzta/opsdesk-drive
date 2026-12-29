use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use drive_sync::{
    event_log::{
        BackupAction, ConflictResolution, EventId, EventLevel, EventLogger, EventRecord, EventSink,
        FileSkipReason, OfflineOperation, PackageMode, PauseReason, ResumeReason, RetryOperation,
        RetryReason, SignInOutcome, SignOutOutcome, StopReason, SyncAction, SyncCycleCounts,
        SyncCycleOutcome, SyncTrigger,
    },
    vault::{Conflict, Unauthorized},
};

const CANARIES: &[&str] = &[
    "CANARY_SECRET_REPORT_2026.docx",
    "CANARY_SECRET_FOLDER",
    "CANARY_WINUSER",
    "canary.alice@secret-corp.example",
    "canary-vault.internal.example",
    "203.0.113.77",
    "CANARY_TOKEN_eyJhbGciOiJIUzI1NiJ9_9876543210",
    "CANARY_SHARE_ID_9999",
    "CANARY_KEY_MATERIAL_ABCD",
    "CANARY_PASSWORD_99!",
    "CANARY_NODE_UUID_11111111",
    "CANARY_SEARCH_QUERY",
    "CANARY_SERVER_REPLY_BODY",
    "CANARY_PANIC_SECRET",
];

fn canary_payload() -> String {
    concat!(
        "file=CANARY_SECRET_REPORT_2026.docx ",
        r"path=C:\Users\CANARY_WINUSER\OpsDesk Drive\CANARY_SECRET_FOLDER\CANARY_SECRET_REPORT_2026.docx ",
        "email=canary.alice@secret-corp.example ",
        "server=https://canary-vault.internal.example:8443 ip=203.0.113.77 ",
        "token=CANARY_TOKEN_eyJhbGciOiJIUzI1NiJ9_9876543210 ",
        "link=https://canary-vault.internal.example/s/CANARY_SHARE_ID_9999#CANARY_KEY_MATERIAL_ABCD ",
        "password=CANARY_PASSWORD_99! node=CANARY_NODE_UUID_11111111 ",
        "search=CANARY_SEARCH_QUERY reply=CANARY_SERVER_REPLY_BODY"
    )
    .to_string()
}

#[derive(Default)]
struct CapturingSink {
    records: Mutex<Vec<EventRecord>>,
}

impl CapturingSink {
    fn snapshot(&self) -> Vec<EventRecord> {
        self.records.lock().unwrap().clone()
    }
}

impl EventSink for CapturingSink {
    fn write(&self, record: &EventRecord) -> bool {
        self.records.lock().unwrap().push(record.clone());
        true
    }
}

struct FailingSink;

impl EventSink for FailingSink {
    fn write(&self, _record: &EventRecord) -> bool {
        false
    }
}

struct PanickingSink;

impl EventSink for PanickingSink {
    fn write(&self, _record: &EventRecord) -> bool {
        panic!("simulated event log sink panic");
    }
}

#[test]
fn every_event_with_marked_fake_data_leaks_nothing() {
    let sink = Arc::new(CapturingSink::default());
    let logger = EventLogger::with_options(
        sink.clone(),
        Duration::ZERO,
        Some("0.1.9"),
        Some("0123456789abcdef"),
        true,
    );

    let payload = canary_payload();
    let conflict_err: anyhow::Error = anyhow::Error::new(Conflict(payload.clone()))
        .context(format!("outer context {payload}"));
    let auth_err: anyhow::Error =
        anyhow::Error::new(Unauthorized).context(format!("auth context {payload}"));
    let io_err: anyhow::Error = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::ConnectionRefused,
        payload.clone(),
    ))
    .context(format!("connect context {payload}"));
    let generic_err: anyhow::Error = anyhow::anyhow!("{payload}");

    // Information events
    logger.log_sync_started(PackageMode::Store);
    logger.log_sign_in_result(SignInOutcome::Succeeded, None);
    logger.log_sign_in_result(SignInOutcome::Failed, Some(&auth_err));
    logger.log_sign_out_result(SignOutOutcome::Succeeded, None);
    logger.log_sign_out_result(SignOutOutcome::Failed, Some(&generic_err));
    logger.log_sync_cycle_started(SyncTrigger::LocalChange);
    logger.log_sync_cycle_finished(
        SyncCycleOutcome::UpToDate,
        450,
        SyncCycleCounts {
            uploaded: 5,
            downloaded: 3,
            deleted: 1,
            conflicts: 1,
            skipped: 2,
            errors: 0,
        },
    );
    logger.log_sync_paused(PauseReason::MeteredConnection);
    logger.log_sync_resumed(ResumeReason::ConditionsCleared);
    logger.log_uploads_finished(5, 0, 0, 450);
    logger.log_downloads_finished(3, 1, 0, 210);
    logger.log_share_created();
    logger.log_item_restored(2);
    logger.log_item_deleted(4);
    logger.log_backup_state_changed(BackupAction::Enabled, 2);
    logger.log_backup_state_changed(BackupAction::Disabled, 1);

    // Warning events
    logger.log_retry(RetryOperation::HttpRequest, RetryReason::ServerError, 2, Some(503));
    logger.log_offline(OfflineOperation::Sync, 1);
    logger.log_sync_conflict(ConflictResolution::NewestWinsVersionKept, 1);
    logger.log_file_skipped(FileSkipReason::IgnoredPattern, 7);

    // Error events
    logger.log_error_or_offline(SyncAction::Sync, OfflineOperation::Sync, &io_err);
    logger.log_action_failed(SyncAction::Sync, Some(&conflict_err));
    logger.log_action_failed(SyncAction::Share, Some(&generic_err));
    logger.log_panic(Some(std::panic::Location::caller()));

    logger.log_sync_stopped(StopReason::Normal);

    let records = sink.snapshot();
    let emitted: HashSet<EventId> = records.iter().map(|r| r.event_id).collect();
    let expected = [
        EventId::SyncStarted,
        EventId::SyncStopped,
        EventId::SignInResult,
        EventId::SignOutResult,
        EventId::SyncCycleStarted,
        EventId::SyncCycleFinished,
        EventId::SyncPaused,
        EventId::SyncResumed,
        EventId::UploadsFinished,
        EventId::DownloadsFinished,
        EventId::ShareChanged,
        EventId::ItemRestored,
        EventId::ItemDeleted,
        EventId::BackupStateChanged,
        EventId::OperationRetried,
        EventId::OfflineDetected,
        EventId::SyncConflict,
        EventId::FileSkipped,
        EventId::ActionFailed,
        EventId::RustPanic,
    ];
    for id in expected {
        assert!(emitted.contains(&id), "missing event {id:?}");
    }

    for record in &records {
        let lower = record.formatted_message.to_ascii_lowercase();
        for canary in CANARIES {
            assert!(
                !lower.contains(&canary.to_ascii_lowercase()),
                "canary '{canary}' leaked into event {:?}: {}",
                record.event_id,
                record.formatted_message
            );
        }
        assert!(
            !lower.contains(r"c:\"),
            "Windows path leaked into event {:?}: {}",
            record.event_id,
            record.formatted_message
        );
        assert!(record.formatted_message.contains("component=sync"));
        assert!(record.formatted_message.contains("version=v0.1.9"));
        assert!(record.formatted_message.contains("run=0123456789abcdef"));
    }

    // Confirm typed safe error fields are still recorded without message text.
    assert!(records.iter().any(|r| {
        r.event_id == EventId::SignInResult
            && r.formatted_message.contains("error_kind=unauthorized")
            && r.formatted_message.contains("http_status=401")
    }));
    assert!(records.iter().any(|r| {
        r.event_id == EventId::ActionFailed
            && r.formatted_message.contains("error_kind=conflict")
            && r.formatted_message.contains("http_status=409")
    }));
}

#[test]
fn rust_panic_is_logged_once_with_only_source_file_and_line_and_keeps_sync_log() {
    let sink = Arc::new(CapturingSink::default());
    let logger = Arc::new(EventLogger::with_options(
        sink.clone(),
        Duration::ZERO,
        Some("0.1.9"),
        Some("fedcba9876543210"),
        true,
    ));
    let sync_log = Arc::new(Mutex::new(Vec::<String>::new()));

    // Mirror crates/drive-sync/src/main.rs panic hook behavior.
    let hook_logger = logger.clone();
    let hook_sync_log = sync_log.clone();
    let prev = std::panic::take_hook();
    // Another test panics on purpose, maybe at the same time.
    let this_test = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() != this_test {
            return;
        }
        hook_sync_log.lock().unwrap().push(format!("crashed: {info}"));
        hook_logger.log_panic(info.location());
    }));

    let expected_line = line!() + 2;
    let caught = std::panic::catch_unwind(|| {
        panic!(
            "CANARY_PANIC_SECRET {}",
            canary_payload()
        );
    });
    std::panic::set_hook(prev);

    assert!(caught.is_err());

    // Local sync.log behavior is preserved.
    let local_lines = sync_log.lock().unwrap();
    assert_eq!(local_lines.len(), 1);
    assert!(local_lines[0].contains("CANARY_PANIC_SECRET"));

    // Event Viewer receives exactly one RustPanic entry with only file basename and line number.
    let records = sink.snapshot();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.event_id, EventId::RustPanic);
    assert_eq!(record.level, EventLevel::Error);
    assert!(record.formatted_message.contains("file=event_log.rs"));
    assert!(record
        .formatted_message
        .contains(&format!("line={expected_line}")));
    assert!(!record.formatted_message.contains('\\'));
    assert!(!record.formatted_message.contains('/'));
    for canary in CANARIES {
        assert!(
            !record
                .formatted_message
                .to_ascii_lowercase()
                .contains(&canary.to_ascii_lowercase()),
            "canary '{canary}' leaked into panic event: {}",
            record.formatted_message
        );
    }
}

#[test]
fn works_normally_when_event_log_cannot_be_written() {
    let failing = EventLogger::with_options(
        Arc::new(FailingSink),
        Duration::from_millis(10),
        Some("0.1.9"),
        None,
        false,
    );
    let panicking = EventLogger::with_options(
        Arc::new(PanickingSink),
        Duration::ZERO,
        Some("0.1.9"),
        None,
        true,
    );

    let err = anyhow::anyhow!("CANARY_SECRET_REPORT_2026.docx");
    for logger in [&failing, &panicking] {
        logger.log_sync_started(PackageMode::Standalone);
        logger.log_uploads_finished(10, 0, 0, 100);
        logger.log_offline(OfflineOperation::Sync, 1);
        logger.log_action_failed(SyncAction::Sync, Some(&err));
        logger.log_panic(Some(std::panic::Location::caller()));
        logger.flush(Duration::from_millis(200));
    }
    failing.shutdown(StopReason::Normal);
    panicking.shutdown(StopReason::Normal);
}

#[test]
fn repeated_events_are_grouped_to_prevent_flooding() {
    let sink = Arc::new(CapturingSink::default());
    let logger = EventLogger::with_options(
        sink.clone(),
        Duration::from_secs(60),
        Some("0.1.9"),
        Some("1111222233334444"),
        true,
    );

    for _ in 0..5000 {
        logger.log_uploads_finished(1, 0, 0, 2);
    }
    for _ in 0..1200 {
        logger.log_downloads_finished(1, 0, 0, 3);
    }
    for _ in 0..400 {
        logger.log_file_skipped(FileSkipReason::IgnoredPattern, 1);
    }
    for _ in 0..200 {
        logger.log_sync_conflict(ConflictResolution::NewestWinsVersionKept, 1);
    }
    for _ in 0..150 {
        logger.log_retry(RetryOperation::HttpRequest, RetryReason::Network, 1, None);
    }

    assert!(sink.snapshot().is_empty());
    logger.flush(Duration::from_secs(1));

    let records = sink.snapshot();
    assert_eq!(records.len(), 5);

    let uploads = records
        .iter()
        .find(|r| r.event_id == EventId::UploadsFinished)
        .unwrap();
    assert!(uploads
        .formatted_message
        .contains("succeeded=5000 failed=0 canceled=0 duration_ms=10000"));

    let downloads = records
        .iter()
        .find(|r| r.event_id == EventId::DownloadsFinished)
        .unwrap();
    assert!(downloads
        .formatted_message
        .contains("succeeded=1200 failed=0 canceled=0 duration_ms=3600"));

    let skipped = records
        .iter()
        .find(|r| r.event_id == EventId::FileSkipped)
        .unwrap();
    assert!(skipped
        .formatted_message
        .contains("reason=ignored_pattern count=400"));

    let conflicts = records
        .iter()
        .find(|r| r.event_id == EventId::SyncConflict)
        .unwrap();
    assert!(conflicts
        .formatted_message
        .contains("resolution=newest_wins_version_kept count=200"));

    let retries = records
        .iter()
        .find(|r| r.event_id == EventId::OperationRetried)
        .unwrap();
    assert!(retries
        .formatted_message
        .contains("operation=http_request reason=network count=150"));
}

#[cfg(windows)]
#[test]
#[ignore = "writes real entries to Windows Event Viewer Application log"]
fn live_windows_event_viewer_write() {
    use drive_sync::event_log::Win32EventLogSink;

    let sink = Arc::new(Win32EventLogSink::new());
    let logger = EventLogger::with_options(
        sink,
        Duration::ZERO,
        Some("0.1.9"),
        None,
        true,
    );
    let canary_err = anyhow::Error::new(Unauthorized).context(canary_payload());
    logger.log_sync_started(PackageMode::Store);
    logger.log_sync_conflict(ConflictResolution::NewestWinsVersionKept, 2);
    logger.log_action_failed(SyncAction::Sync, Some(&canary_err));
    logger.flush(Duration::from_secs(1));
    println!("LIVE_RUN_ID={}", logger.run_id());
}

