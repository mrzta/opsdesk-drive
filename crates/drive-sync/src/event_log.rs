//! Privacy-enforcing Windows Event Viewer logging for OpsDesk Drive's background sync daemon.
//!
//! Uses Win32 `RegisterEventSourceW` + `ReportEventW` directly under source `"OpsDeskDrive"` so
//! standard non-admin users and Microsoft Store MSIX packages can log to the Windows Application
//! event log without touching HKLM or requesting elevation.
//!
//! Privacy is enforced by the API itself: every logging method takes only fixed event IDs,
//! typed enums, numbers, or sanitized error/panic classifiers. No method accepts free-form text,
//! file names, paths, account data, or raw error/panic messages.

use std::{
    collections::HashMap,
    panic::Location,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
        Arc, Mutex, OnceLock, PoisonError,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use uuid::Uuid;

/// The version of the app this is built for, set by the scripts that build releases.
const APP_VERSION: &str = match option_env!("OPSDESK_APP_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

pub const SOURCE_NAME: &str = "OpsDeskDrive";
const MAX_QUEUE_SIZE: usize = 256;
const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventLevel {
    Information,
    Warning,
    Error,
}

impl EventLevel {
    fn label(self) -> &'static str {
        match self {
            Self::Information => "Information",
            Self::Warning => "Warning",
            Self::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum EventId {
    SyncStarted = 1003,
    SyncStopped = 1004,

    SignInResult = 1101,
    SignOutResult = 1102,

    SyncCycleStarted = 1201,
    SyncCycleFinished = 1202,
    SyncPaused = 1203,
    SyncResumed = 1204,

    UploadsFinished = 1301,
    DownloadsFinished = 1302,

    ShareChanged = 1401,

    ItemRestored = 1501,
    ItemDeleted = 1502,

    BackupStateChanged = 1701,

    OperationRetried = 2001,
    OfflineDetected = 2002,
    SyncConflict = 2003,
    FileSkipped = 2004,

    ActionFailed = 3001,
    RustPanic = 3003,
}

impl EventId {
    fn name(self) -> &'static str {
        match self {
            Self::SyncStarted => "SyncStarted",
            Self::SyncStopped => "SyncStopped",
            Self::SignInResult => "SignInResult",
            Self::SignOutResult => "SignOutResult",
            Self::SyncCycleStarted => "SyncCycleStarted",
            Self::SyncCycleFinished => "SyncCycleFinished",
            Self::SyncPaused => "SyncPaused",
            Self::SyncResumed => "SyncResumed",
            Self::UploadsFinished => "UploadsFinished",
            Self::DownloadsFinished => "DownloadsFinished",
            Self::ShareChanged => "ShareChanged",
            Self::ItemRestored => "ItemRestored",
            Self::ItemDeleted => "ItemDeleted",
            Self::BackupStateChanged => "BackupStateChanged",
            Self::OperationRetried => "OperationRetried",
            Self::OfflineDetected => "OfflineDetected",
            Self::SyncConflict => "SyncConflict",
            Self::FileSkipped => "FileSkipped",
            Self::ActionFailed => "ActionFailed",
            Self::RustPanic => "RustPanic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageMode {
    Store,
    Standalone,
}

impl PackageMode {
    fn token(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Standalone => "standalone",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Normal,
    SignOut,
    Error,
}

impl StopReason {
    fn token(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::SignOut => "sign_out",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInOutcome {
    Succeeded,
    Failed,
}

impl SignInOutcome {
    fn token(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignOutOutcome {
    Succeeded,
    Failed,
}

impl SignOutOutcome {
    fn token(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTrigger {
    Initial,
    LocalChange,
    RemoteChange,
    Manual,
    Periodic,
    Retry,
}

impl SyncTrigger {
    fn token(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::LocalChange => "local_change",
            Self::RemoteChange => "remote_change",
            Self::Manual => "manual",
            Self::Periodic => "periodic",
            Self::Retry => "retry",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncCycleOutcome {
    UpToDate,
    NeedsAttention,
    Partial,
    Failed,
}

impl SyncCycleOutcome {
    fn token(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::NeedsAttention => "needs_attention",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    User,
    MeteredConnection,
    BatterySaver,
}

impl PauseReason {
    fn token(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::MeteredConnection => "metered_connection",
            Self::BatterySaver => "battery_saver",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeReason {
    User,
    ConditionsCleared,
}

impl ResumeReason {
    fn token(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::ConditionsCleared => "conditions_cleared",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupAction {
    Enabled,
    Disabled,
    RemovedMissing,
    KeptMissing,
}

impl BackupAction {
    fn token(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::RemovedMissing => "removed_missing",
            Self::KeptMissing => "kept_missing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RetryOperation {
    Sync,
    Backup,
    HttpRequest,
    Connect,
}

impl RetryOperation {
    fn token(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Backup => "backup",
            Self::HttpRequest => "http_request",
            Self::Connect => "connect",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RetryReason {
    Network,
    Timeout,
    ServerError,
    Conflict,
    InUse,
    Other,
}

impl RetryReason {
    fn token(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::ServerError => "server_error",
            Self::Conflict => "conflict",
            Self::InUse => "in_use",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OfflineOperation {
    Sync,
    Backup,
    HttpRequest,
    Download,
}

impl OfflineOperation {
    fn token(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Backup => "backup",
            Self::HttpRequest => "http_request",
            Self::Download => "download",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictResolution {
    NewestWinsVersionKept,
    RetryNeeded,
}

impl ConflictResolution {
    fn token(self) -> &'static str {
        match self {
            Self::NewestWinsVersionKept => "newest_wins_version_kept",
            Self::RetryNeeded => "retry_needed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileSkipReason {
    IgnoredPattern,
    InUse,
    ReparsePoint,
    OnlineOnly,
    DifferentVault,
    DamagedMetadata,
    Unreadable,
    Other,
}

impl FileSkipReason {
    fn token(self) -> &'static str {
        match self {
            Self::IgnoredPattern => "ignored_pattern",
            Self::InUse => "in_use",
            Self::ReparsePoint => "reparse_point",
            Self::OnlineOnly => "online_only",
            Self::DifferentVault => "different_vault",
            Self::DamagedMetadata => "damaged_metadata",
            Self::Unreadable => "unreadable",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncAction {
    SignIn,
    SignOut,
    Sync,
    Backup,
    Download,
    Delete,
    Restore,
    Share,
    ExplorerCommand,
    Connect,
    Other,
}

impl SyncAction {
    fn token(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::SignOut => "sign_out",
            Self::Sync => "sync",
            Self::Backup => "backup",
            Self::Download => "download",
            Self::Delete => "delete",
            Self::Restore => "restore",
            Self::Share => "share",
            Self::ExplorerCommand => "explorer_command",
            Self::Connect => "connect",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    None,
    Offline,
    Timeout,
    Unauthorized,
    ServerError,
    Conflict,
    CryptoOrIntegrity,
    Io,
    WindowsError,
    Other,
}

impl ErrorCategory {
    fn token(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Offline => "offline",
            Self::Timeout => "timeout",
            Self::Unauthorized => "unauthorized",
            Self::ServerError => "server_error",
            Self::Conflict => "conflict",
            Self::CryptoOrIntegrity => "crypto_or_integrity",
            Self::Io => "io",
            Self::WindowsError => "windows_error",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafeErrorInfo {
    pub category: ErrorCategory,
    pub http_status: Option<u16>,
    pub os_error: Option<i32>,
    pub hresult: Option<i32>,
}

impl SafeErrorInfo {
    /// Classifies an error strictly by inspecting typed error causes in its chain.
    /// Never reads Display/Debug text or raw messages.
    pub fn from_anyhow(err: &anyhow::Error) -> Self {
        let mut category = ErrorCategory::Other;
        let mut http_status = None;
        let mut os_error = None;
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut hresult = None;

        for cause in err.chain() {
            if cause.is::<crate::vault::Unauthorized>() {
                category = ErrorCategory::Unauthorized;
                http_status = Some(401);
                break;
            }
            if cause.is::<crate::vault::Conflict>() {
                category = ErrorCategory::Conflict;
                http_status = Some(409);
                break;
            }
            if let Some(server) = cause.downcast_ref::<crate::vault::ServerStatus>() {
                category = ErrorCategory::ServerError;
                http_status = Some(server.status);
                break;
            }
            if let Some(req) = cause.downcast_ref::<reqwest::Error>() {
                if let Some(status) = req.status() {
                    category = ErrorCategory::ServerError;
                    http_status = Some(status.as_u16());
                } else if req.is_timeout() {
                    category = ErrorCategory::Timeout;
                } else {
                    category = ErrorCategory::Offline;
                }
                break;
            }
            if cause.is::<drive_core::CoreError>() {
                category = ErrorCategory::CryptoOrIntegrity;
                break;
            }
            #[cfg(windows)]
            if let Some(win) = cause.downcast_ref::<windows::core::Error>() {
                category = ErrorCategory::WindowsError;
                hresult = Some(win.code().0);
                break;
            }
            if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
                category = match io_err.kind() {
                    std::io::ErrorKind::TimedOut => ErrorCategory::Timeout,
                    std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected => ErrorCategory::Offline,
                    _ => ErrorCategory::Io,
                };
                os_error = io_err.raw_os_error();
                break;
            }
        }

        Self {
            category,
            http_status,
            os_error,
            hresult,
        }
    }

    pub fn is_offline(&self) -> bool {
        matches!(self.category, ErrorCategory::Offline | ErrorCategory::Timeout)
    }
}

/// Safe aggregate counts from one sync cycle (no paths, names, or sizes).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncCycleCounts {
    pub uploaded: u32,
    pub downloaded: u32,
    pub deleted: u32,
    pub conflicts: u32,
    pub skipped: u32,
    pub errors: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    pub event_id: EventId,
    pub level: EventLevel,
    pub formatted_message: String,
}

/// Sink abstraction so unit tests can capture events or simulate Event Log write failures.
pub trait EventSink: Send + Sync {
    fn write(&self, record: &EventRecord) -> bool;
}

/// Win32 Event Viewer sink using RegisterEventSourceW + ReportEventW without admin rights.
#[cfg(windows)]
pub struct Win32EventLogSink {
    state: Mutex<Win32SinkState>,
}

#[cfg(windows)]
struct Win32SinkState {
    handle: Option<isize>,
    next_retry: Option<Instant>,
}

#[cfg(windows)]
impl Win32EventLogSink {
    const RETRY_COOLDOWN: Duration = Duration::from_secs(60);

    pub fn new() -> Self {
        Self {
            state: Mutex::new(Win32SinkState {
                handle: None,
                next_retry: None,
            }),
        }
    }

    fn close_locked(state: &mut Win32SinkState) {
        use windows::Win32::{Foundation::HANDLE, System::EventLog::DeregisterEventSource};
        if let Some(raw) = state.handle.take() {
            let _ = unsafe { DeregisterEventSource(HANDLE(raw as *mut _)) };
        }
    }
}

#[cfg(windows)]
impl Default for Win32EventLogSink {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl Drop for Win32EventLogSink {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Self::close_locked(&mut state);
    }
}

#[cfg(windows)]
impl EventSink for Win32EventLogSink {
    fn write(&self, record: &EventRecord) -> bool {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            core::PCWSTR,
            Win32::{
                Foundation::HANDLE,
                System::EventLog::{
                    RegisterEventSourceW, ReportEventW, EVENTLOG_ERROR_TYPE,
                    EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE,
                },
            },
        };

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let handle = match state.handle {
            Some(raw) => HANDLE(raw as *mut _),
            None => {
                if state.next_retry.is_some_and(|at| Instant::now() < at) {
                    return false;
                }
                let source_wide: Vec<u16> = std::ffi::OsStr::new(SOURCE_NAME)
                    .encode_wide()
                    .chain([0])
                    .collect();
                match unsafe { RegisterEventSourceW(None, PCWSTR(source_wide.as_ptr())) } {
                    Ok(h) if !h.is_invalid() => {
                        state.handle = Some(h.0 as isize);
                        state.next_retry = None;
                        h
                    }
                    _ => {
                        state.next_retry = Some(Instant::now() + Self::RETRY_COOLDOWN);
                        return false;
                    }
                }
            }
        };

        // Set Severity (bits 31-30) and Customer bit (bit 29 = 0x2000_0000) so Event Viewer
        // displays the lower 16-bit Event ID and never substitutes unrelated Win32 system
        // error messages (e.g. 1001, 1201, 1301) that would hide our event text.
        let (event_type, win32_event_id) = match record.level {
            EventLevel::Information => (
                EVENTLOG_INFORMATION_TYPE,
                0x6000_0000u32 | ((record.event_id as u32) & 0xFFFF),
            ),
            EventLevel::Warning => (
                EVENTLOG_WARNING_TYPE,
                0xA000_0000u32 | ((record.event_id as u32) & 0xFFFF),
            ),
            EventLevel::Error => (
                EVENTLOG_ERROR_TYPE,
                0xE000_0000u32 | ((record.event_id as u32) & 0xFFFF),
            ),
        };
        let message_wide: Vec<u16> = std::ffi::OsStr::new(&record.formatted_message)
            .encode_wide()
            .chain([0])
            .collect();
        let strings = [PCWSTR(message_wide.as_ptr())];
        // Pass None for lpusersid so the Windows account SID/name is never attached.
        let ok = unsafe {
            ReportEventW(
                handle,
                event_type,
                0,
                win32_event_id,
                None,
                0,
                Some(&strings),
                None,
            )
            .is_ok()
        };
        if !ok {
            Self::close_locked(&mut state);
            state.next_retry = Some(Instant::now() + Self::RETRY_COOLDOWN);
        }
        ok
    }
}

#[cfg(not(windows))]
pub struct NoopEventLogSink;

#[cfg(not(windows))]
impl EventSink for NoopEventLogSink {
    fn write(&self, _record: &EventRecord) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GroupKey {
    event_id: EventId,
    discriminator: String,
}

struct CoalescedBucket {
    event_id: EventId,
    level: EventLevel,
    fixed_message: &'static str,
    details_prefix: String,
    is_transfer_batch: bool,
    created_at: Instant,
    count: u64,
    succeeded: u64,
    failed: u64,
    canceled: u64,
    duration_ms: u64,
}

enum WorkerCommand {
    Immediate(EventRecord),
    Grouped {
        key: GroupKey,
        level: EventLevel,
        fixed_message: &'static str,
        details_prefix: String,
        count: u64,
    },
    TransferBatch {
        event_id: EventId,
        fixed_message: &'static str,
        succeeded: u64,
        failed: u64,
        canceled: u64,
        duration_ms: u64,
    },
    Flush(mpsc::Sender<()>),
    Shutdown(mpsc::Sender<()>),
}

pub struct EventLogger {
    sink: Arc<dyn EventSink>,
    version: String,
    run_id: String,
    started_at: Instant,
    coalesce_window: Duration,
    sender: Option<SyncSender<WorkerCommand>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    sync_buckets: Mutex<HashMap<GroupKey, CoalescedBucket>>,
    panic_guard: AtomicBool,
}

impl EventLogger {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self::with_options(sink, DEFAULT_COALESCE_WINDOW, None, None, false)
    }

    pub fn with_options(
        sink: Arc<dyn EventSink>,
        coalesce_window: Duration,
        app_version: Option<&str>,
        run_id: Option<&str>,
        synchronous: bool,
    ) -> Self {
        let version = sanitize_version(app_version.unwrap_or(APP_VERSION));
        let run_id = sanitize_run_id(run_id.unwrap_or(&generate_run_id()));

        let (sender, worker) = if synchronous {
            (None, None)
        } else {
            let (tx, rx) = mpsc::sync_channel(MAX_QUEUE_SIZE);
            let sink_clone = sink.clone();
            let version_clone = version.clone();
            let run_id_clone = run_id.clone();
            let handle = thread::Builder::new()
                .name("opsdesk-event-log".to_string())
                .spawn(move || {
                    worker_loop(rx, sink_clone, version_clone, run_id_clone, coalesce_window);
                })
                .ok();
            (handle.as_ref().map(|_| tx), handle)
        };

        Self {
            sink,
            version,
            run_id,
            started_at: Instant::now(),
            coalesce_window,
            sender,
            worker: Mutex::new(worker),
            sync_buckets: Mutex::new(HashMap::new()),
            panic_guard: AtomicBool::new(false),
        }
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn uptime_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    // -------------------------------------------------------------------------
    // Information events
    // -------------------------------------------------------------------------

    pub fn log_sync_started(&self, package_mode: PackageMode) {
        self.send_immediate(
            EventId::SyncStarted,
            EventLevel::Information,
            "Background sync started.",
            format!("packaged={}", package_mode.token()),
        );
    }

    pub fn log_sync_stopped(&self, reason: StopReason) {
        self.flush(Duration::from_millis(500));
        let record = format_record(
            &self.version,
            &self.run_id,
            EventId::SyncStopped,
            EventLevel::Information,
            "Background sync stopped.",
            &format!("uptime_ms={} reason={}", self.uptime_ms(), reason.token()),
        );
        self.safe_write(&record);
    }

    pub fn log_sign_in_result(&self, outcome: SignInOutcome, err: Option<&anyhow::Error>) {
        let mut details = format!("outcome={} flow=sync_daemon", outcome.token());
        if let Some(err) = err {
            append_error_details(&mut details, SafeErrorInfo::from_anyhow(err));
        }
        let level = match outcome {
            SignInOutcome::Succeeded => EventLevel::Information,
            SignInOutcome::Failed => EventLevel::Error,
        };
        self.send_immediate(EventId::SignInResult, level, "Sync sign-in completed.", details);
    }

    pub fn log_sign_out_result(&self, outcome: SignOutOutcome, err: Option<&anyhow::Error>) {
        let mut details = format!("outcome={}", outcome.token());
        if let Some(err) = err {
            append_error_details(&mut details, SafeErrorInfo::from_anyhow(err));
        }
        self.send_immediate(
            EventId::SignOutResult,
            EventLevel::Information,
            "Sync sign-out completed.",
            details,
        );
    }

    pub fn log_sync_cycle_started(&self, trigger: SyncTrigger) {
        self.send_immediate(
            EventId::SyncCycleStarted,
            EventLevel::Information,
            "Sync cycle started.",
            format!("trigger={}", trigger.token()),
        );
    }

    pub fn log_sync_cycle_finished(
        &self,
        outcome: SyncCycleOutcome,
        duration_ms: u64,
        counts: SyncCycleCounts,
    ) {
        let details = format!(
            "outcome={} duration_ms={} uploaded={} downloaded={} deleted={} conflicts={} skipped={} errors={}",
            outcome.token(),
            duration_ms,
            counts.uploaded,
            counts.downloaded,
            counts.deleted,
            counts.conflicts,
            counts.skipped,
            counts.errors,
        );
        let level = match outcome {
            SyncCycleOutcome::Failed => EventLevel::Error,
            SyncCycleOutcome::NeedsAttention | SyncCycleOutcome::Partial => EventLevel::Warning,
            SyncCycleOutcome::UpToDate => EventLevel::Information,
        };
        self.send_immediate(
            EventId::SyncCycleFinished,
            level,
            "Sync cycle finished.",
            details,
        );
    }

    pub fn log_sync_paused(&self, reason: PauseReason) {
        self.send_immediate(
            EventId::SyncPaused,
            EventLevel::Information,
            "Sync paused.",
            format!("reason={}", reason.token()),
        );
    }

    pub fn log_sync_resumed(&self, reason: ResumeReason) {
        self.send_immediate(
            EventId::SyncResumed,
            EventLevel::Information,
            "Sync resumed.",
            format!("reason={}", reason.token()),
        );
    }

    pub fn log_uploads_finished(&self, succeeded: u32, failed: u32, canceled: u32, duration_ms: u64) {
        if succeeded == 0 && failed == 0 && canceled == 0 {
            return;
        }
        self.send_transfer_batch(
            EventId::UploadsFinished,
            "Uploads finished.",
            u64::from(succeeded),
            u64::from(failed),
            u64::from(canceled),
            duration_ms,
        );
    }

    pub fn log_downloads_finished(&self, succeeded: u32, failed: u32, canceled: u32, duration_ms: u64) {
        if succeeded == 0 && failed == 0 && canceled == 0 {
            return;
        }
        self.send_transfer_batch(
            EventId::DownloadsFinished,
            "Downloads finished.",
            u64::from(succeeded),
            u64::from(failed),
            u64::from(canceled),
            duration_ms,
        );
    }

    pub fn log_share_created(&self) {
        self.send_immediate(
            EventId::ShareChanged,
            EventLevel::Information,
            "Share link created.",
            "action=created target=file has_expiry=false has_password=false".to_string(),
        );
    }

    pub fn log_item_restored(&self, count: u32) {
        if count == 0 {
            return;
        }
        self.send_immediate(
            EventId::ItemRestored,
            EventLevel::Information,
            "Item restored.",
            format!("source=delete_guard count={count}"),
        );
    }

    pub fn log_item_deleted(&self, count: u32) {
        if count == 0 {
            return;
        }
        self.send_immediate(
            EventId::ItemDeleted,
            EventLevel::Information,
            "Item deleted.",
            format!("kind=sync count={count}"),
        );
    }

    pub fn log_backup_state_changed(&self, action: BackupAction, active_folders: u32) {
        self.send_immediate(
            EventId::BackupStateChanged,
            EventLevel::Information,
            "Backup setting changed.",
            format!("action={} active_folders={active_folders}", action.token()),
        );
    }

    // -------------------------------------------------------------------------
    // Warning events
    // -------------------------------------------------------------------------

    pub fn log_retry(
        &self,
        operation: RetryOperation,
        reason: RetryReason,
        count: u32,
        http_status: Option<u16>,
    ) {
        let count = u64::from(count.max(1));
        let status = http_status.filter(|&s| (100..=599).contains(&s));
        let details_prefix = match status {
            Some(code) => format!(
                "operation={} reason={} http_status={code}",
                operation.token(),
                reason.token()
            ),
            None => format!("operation={} reason={}", operation.token(), reason.token()),
        };
        let key = GroupKey {
            event_id: EventId::OperationRetried,
            discriminator: format!("{}|{}|{:?}", operation.token(), reason.token(), status),
        };
        self.send_grouped(
            key,
            EventLevel::Warning,
            "Operation retried.",
            details_prefix,
            count,
        );
    }

    pub fn log_offline(&self, operation: OfflineOperation, count: u32) {
        let count = u64::from(count.max(1));
        let key = GroupKey {
            event_id: EventId::OfflineDetected,
            discriminator: operation.token().to_string(),
        };
        self.send_grouped(
            key,
            EventLevel::Warning,
            "Offline or network unreachable.",
            format!("operation={}", operation.token()),
            count,
        );
    }

    pub fn log_sync_conflict(&self, resolution: ConflictResolution, count: u32) {
        let count = u64::from(count.max(1));
        let key = GroupKey {
            event_id: EventId::SyncConflict,
            discriminator: resolution.token().to_string(),
        };
        self.send_grouped(
            key,
            EventLevel::Warning,
            "Sync conflict detected.",
            format!("resolution={}", resolution.token()),
            count,
        );
    }

    pub fn log_file_skipped(&self, reason: FileSkipReason, count: u32) {
        if count == 0 {
            return;
        }
        let key = GroupKey {
            event_id: EventId::FileSkipped,
            discriminator: reason.token().to_string(),
        };
        self.send_grouped(
            key,
            EventLevel::Warning,
            "File skipped.",
            format!("reason={}", reason.token()),
            u64::from(count),
        );
    }

    // -------------------------------------------------------------------------
    // Error events
    // -------------------------------------------------------------------------

    pub fn log_action_failed(&self, action: SyncAction, err: Option<&anyhow::Error>) {
        let info = err.map(SafeErrorInfo::from_anyhow);
        let mut details = format!("action={}", action.token());
        if let Some(info) = info {
            append_error_details(&mut details, info);
        } else {
            details.push_str(" error_kind=other");
        }
        let key = GroupKey {
            event_id: EventId::ActionFailed,
            discriminator: details.clone(),
        };
        self.send_grouped(key, EventLevel::Error, "Action failed.", details, 1);
    }

    pub fn log_error_or_offline(
        &self,
        action: SyncAction,
        offline_op: OfflineOperation,
        err: &anyhow::Error,
    ) {
        let info = SafeErrorInfo::from_anyhow(err);
        if info.is_offline() {
            self.log_offline(offline_op, 1);
        }
        self.log_action_failed(action, Some(err));
    }

    /// Logs a Rust panic synchronously using ONLY the sanitized source file basename and line number.
    /// Never logs the panic message or any directory path.
    pub fn log_panic(&self, location: Option<&Location<'_>>) {
        // Prevent re-entrant panic logging if anything inside the sink misbehaves.
        if self.panic_guard.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (file, line) = match location {
                Some(loc) => (sanitize_source_file_name(loc.file()), loc.line()),
                None => ("unknown".to_string(), 0),
            };
            let record = format_record(
                &self.version,
                &self.run_id,
                EventId::RustPanic,
                EventLevel::Error,
                "Unhandled Rust panic.",
                &format!("file={file} line={line}"),
            );
            self.safe_write(&record);
        }));
        self.panic_guard.store(false, Ordering::Release);
    }

    /// Flushes all pending queued and coalesced events.
    pub fn flush(&self, timeout: Duration) {
        if let Some(sender) = &self.sender {
            let (done_tx, done_rx) = mpsc::channel();
            if sender.try_send(WorkerCommand::Flush(done_tx)).is_ok() {
                let _ = done_rx.recv_timeout(timeout);
            }
            return;
        }
        self.flush_sync_buckets();
    }

    pub fn shutdown(&self, reason: StopReason) {
        self.log_sync_stopped(reason);
        let Some(sender) = &self.sender else { return };
        let (done_tx, done_rx) = mpsc::channel();
        let stopped = sender.try_send(WorkerCommand::Shutdown(done_tx)).is_ok()
            && done_rx.recv_timeout(Duration::from_millis(500)).is_ok();
        // A Windows log that hangs must not keep the program from closing.
        if !stopped {
            return;
        }
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }

    fn send_immediate(
        &self,
        event_id: EventId,
        level: EventLevel,
        fixed_message: &'static str,
        details: String,
    ) {
        let record = format_record(
            &self.version,
            &self.run_id,
            event_id,
            level,
            fixed_message,
            &details,
        );
        if let Some(sender) = &self.sender {
            let _ = sender.try_send(WorkerCommand::Immediate(record));
        } else {
            self.safe_write(&record);
        }
    }

    fn send_grouped(
        &self,
        key: GroupKey,
        level: EventLevel,
        fixed_message: &'static str,
        details_prefix: String,
        count: u64,
    ) {
        if let Some(sender) = &self.sender {
            let _ = sender.try_send(WorkerCommand::Grouped {
                key,
                level,
                fixed_message,
                details_prefix,
                count,
            });
            return;
        }

        let mut buckets = self
            .sync_buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        insert_grouped(&mut buckets, key, level, fixed_message, details_prefix, count);
        let flush_now = self.coalesce_window.is_zero();
        drop(buckets);
        if flush_now {
            self.flush_sync_buckets();
        }
    }

    fn send_transfer_batch(
        &self,
        event_id: EventId,
        fixed_message: &'static str,
        succeeded: u64,
        failed: u64,
        canceled: u64,
        duration_ms: u64,
    ) {
        if let Some(sender) = &self.sender {
            let _ = sender.try_send(WorkerCommand::TransferBatch {
                event_id,
                fixed_message,
                succeeded,
                failed,
                canceled,
                duration_ms,
            });
            return;
        }

        let mut buckets = self
            .sync_buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        insert_transfer_batch(
            &mut buckets,
            event_id,
            fixed_message,
            succeeded,
            failed,
            canceled,
            duration_ms,
        );
        let flush_now = self.coalesce_window.is_zero();
        drop(buckets);
        if flush_now {
            self.flush_sync_buckets();
        }
    }

    fn flush_sync_buckets(&self) {
        let drained: Vec<CoalescedBucket> = {
            let mut buckets = self
                .sync_buckets
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            buckets.drain().map(|(_, b)| b).collect()
        };
        for bucket in drained {
            let record = format_bucket(&self.version, &self.run_id, &bucket);
            self.safe_write(&record);
        }
    }

    fn safe_write(&self, record: &EventRecord) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.sink.write(record);
        }));
    }
}

fn worker_loop(
    rx: mpsc::Receiver<WorkerCommand>,
    sink: Arc<dyn EventSink>,
    version: String,
    run_id: String,
    coalesce_window: Duration,
) {
    let mut buckets: HashMap<GroupKey, CoalescedBucket> = HashMap::new();
    loop {
        let wait = next_wait(&buckets, coalesce_window);
        match rx.recv_timeout(wait) {
            Ok(WorkerCommand::Immediate(record)) => {
                let _ = sink.write(&record);
            }
            Ok(WorkerCommand::Grouped {
                key,
                level,
                fixed_message,
                details_prefix,
                count,
            }) => {
                insert_grouped(&mut buckets, key, level, fixed_message, details_prefix, count);
            }
            Ok(WorkerCommand::TransferBatch {
                event_id,
                fixed_message,
                succeeded,
                failed,
                canceled,
                duration_ms,
            }) => {
                insert_transfer_batch(
                    &mut buckets,
                    event_id,
                    fixed_message,
                    succeeded,
                    failed,
                    canceled,
                    duration_ms,
                );
            }
            Ok(WorkerCommand::Flush(done)) => {
                drain_buckets(&mut buckets, true, coalesce_window, &version, &run_id, &sink);
                let _ = done.send(());
            }
            Ok(WorkerCommand::Shutdown(done)) => {
                drain_buckets(&mut buckets, true, coalesce_window, &version, &run_id, &sink);
                let _ = done.send(());
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                drain_buckets(&mut buckets, true, coalesce_window, &version, &run_id, &sink);
                return;
            }
        }
        drain_buckets(&mut buckets, false, coalesce_window, &version, &run_id, &sink);
    }
}

fn next_wait(buckets: &HashMap<GroupKey, CoalescedBucket>, window: Duration) -> Duration {
    let Some(earliest) = buckets.values().map(|b| b.created_at + window).min() else {
        return Duration::from_secs(5);
    };
    earliest.saturating_duration_since(Instant::now())
}

fn insert_grouped(
    buckets: &mut HashMap<GroupKey, CoalescedBucket>,
    key: GroupKey,
    level: EventLevel,
    fixed_message: &'static str,
    details_prefix: String,
    count: u64,
) {
    if let Some(existing) = buckets.get_mut(&key) {
        existing.count = existing.count.saturating_add(count);
        return;
    }
    if buckets.len() >= MAX_QUEUE_SIZE {
        return;
    }
    let event_id = key.event_id;
    buckets.insert(
        key,
        CoalescedBucket {
            event_id,
            level,
            fixed_message,
            details_prefix,
            is_transfer_batch: false,
            created_at: Instant::now(),
            count,
            succeeded: 0,
            failed: 0,
            canceled: 0,
            duration_ms: 0,
        },
    );
}

fn insert_transfer_batch(
    buckets: &mut HashMap<GroupKey, CoalescedBucket>,
    event_id: EventId,
    fixed_message: &'static str,
    succeeded: u64,
    failed: u64,
    canceled: u64,
    duration_ms: u64,
) {
    let key = GroupKey {
        event_id,
        discriminator: "batch".to_string(),
    };
    if let Some(existing) = buckets.get_mut(&key) {
        existing.succeeded = existing.succeeded.saturating_add(succeeded);
        existing.failed = existing.failed.saturating_add(failed);
        existing.canceled = existing.canceled.saturating_add(canceled);
        existing.duration_ms = existing.duration_ms.saturating_add(duration_ms);
        return;
    }
    if buckets.len() >= MAX_QUEUE_SIZE {
        return;
    }
    buckets.insert(
        key,
        CoalescedBucket {
            event_id,
            level: EventLevel::Information,
            fixed_message,
            details_prefix: String::new(),
            is_transfer_batch: true,
            created_at: Instant::now(),
            count: 0,
            succeeded,
            failed,
            canceled,
            duration_ms,
        },
    );
}

fn drain_buckets(
    buckets: &mut HashMap<GroupKey, CoalescedBucket>,
    force: bool,
    window: Duration,
    version: &str,
    run_id: &str,
    sink: &Arc<dyn EventSink>,
) {
    let now = Instant::now();
    let due_keys: Vec<GroupKey> = buckets
        .iter()
        .filter(|(_, b)| force || now.saturating_duration_since(b.created_at) >= window)
        .map(|(k, _)| k.clone())
        .collect();
    for key in due_keys {
        if let Some(bucket) = buckets.remove(&key) {
            let record = format_bucket(version, run_id, &bucket);
            let _ = sink.write(&record);
        }
    }
}

fn format_bucket(version: &str, run_id: &str, bucket: &CoalescedBucket) -> EventRecord {
    let details = if bucket.is_transfer_batch {
        format!(
            "succeeded={} failed={} canceled={} duration_ms={}",
            bucket.succeeded, bucket.failed, bucket.canceled, bucket.duration_ms
        )
    } else {
        format!("{} count={}", bucket.details_prefix, bucket.count)
    };
    format_record(
        version,
        run_id,
        bucket.event_id,
        bucket.level,
        bucket.fixed_message,
        &details,
    )
}

fn format_record(
    version: &str,
    run_id: &str,
    event_id: EventId,
    level: EventLevel,
    fixed_message: &str,
    details: &str,
) -> EventRecord {
    let mut text = String::with_capacity(256);
    text.push_str("OpsDesk Drive event\n");
    text.push_str(&format!("event={} ({})\n", event_id.name(), event_id as u32));
    text.push_str(&format!("level={}\n", level.label()));
    text.push_str("component=sync\n");
    text.push_str(&format!("version={version}\n"));
    text.push_str(&format!("run={run_id}\n"));
    text.push_str(&format!("message={fixed_message}"));
    if !details.is_empty() {
        text.push('\n');
        text.push_str(details);
    }
    EventRecord {
        event_id,
        level,
        formatted_message: text,
    }
}

fn append_error_details(details: &mut String, info: SafeErrorInfo) {
    details.push_str(" error_kind=");
    details.push_str(info.category.token());
    if let Some(status) = info.http_status {
        details.push_str(&format!(" http_status={status}"));
    }
    if let Some(os_err) = info.os_error {
        details.push_str(&format!(" os_error={os_err}"));
    }
    if let Some(hr) = info.hresult {
        details.push_str(&format!(" hresult=0x{:08X}", hr as u32));
    }
}

/// Extracts strictly the source file basename (no directories, drive letters, or user paths).
pub(crate) fn sanitize_source_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

fn sanitize_version(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, '.' | 'v' | 'V'))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if cleaned.is_empty() {
        "v0.0.0".to_string()
    } else if cleaned.starts_with('v') {
        cleaned
    } else {
        format!("v{cleaned}")
    }
}

fn sanitize_run_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .take(32)
        .collect();
    if cleaned.is_empty() {
        generate_run_id()
    } else {
        cleaned
    }
}

fn generate_run_id() -> String {
    let bytes = Uuid::new_v4();
    let hex = bytes.simple().to_string();
    hex[..16].to_string()
}

// -----------------------------------------------------------------------------
// Global singleton used by OpsDeskDriveSync.exe
// -----------------------------------------------------------------------------

static GLOBAL: OnceLock<EventLogger> = OnceLock::new();

pub fn global() -> &'static EventLogger {
    GLOBAL.get_or_init(|| {
        #[cfg(windows)]
        let sink: Arc<dyn EventSink> = Arc::new(Win32EventLogSink::new());
        #[cfg(not(windows))]
        let sink: Arc<dyn EventSink> = Arc::new(NoopEventLogSink);
        EventLogger::new(sink)
    })
}

pub fn log_panic(location: Option<&Location<'_>>) {
    global().log_panic(location);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_source_file_strips_directories_and_user_paths() {
        assert_eq!(
            sanitize_source_file_name(
                r"C:\Users\CANARY_WINUSER\Documents\opsdesk-drive\crates\drive-sync\src\main.rs"
            ),
            "main.rs"
        );
        assert_eq!(
            sanitize_source_file_name("/home/alice/opsdesk-drive/crates/drive-sync/src/engine.rs"),
            "engine.rs"
        );
        assert_eq!(sanitize_source_file_name(""), "unknown");
        assert_eq!(sanitize_source_file_name(r"C:\Users\secret\"), "unknown");
    }
}

