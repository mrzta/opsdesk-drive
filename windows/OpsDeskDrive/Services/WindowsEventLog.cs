using System.Collections.Concurrent;
using System.Diagnostics;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public enum AppEventLevel
{
    Information,
    Warning,
    Error,
}

public enum AppEventComponent
{
    App,
    Sync,
}

/// <summary>
/// Fixed Windows Event Viewer event IDs shared between the WinUI app and the Rust sync daemon.
/// </summary>
public enum AppEventId : uint
{
    AppStarted = 1001,
    AppStopped = 1002,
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
    FileRequestChanged = 1402,

    ItemRestored = 1501,
    ItemDeleted = 1502,

    SettingChanged = 1601,

    BackupStateChanged = 1701,

    UpdateInstalled = 1801,

    OperationRetried = 2001,
    OfflineDetected = 2002,
    SyncConflict = 2003,
    FileSkipped = 2004,

    ActionFailed = 3001,
    UnhandledException = 3002,
    RustPanic = 3003,
}

public enum AppPackageMode
{
    Store,
    Standalone,
}

public enum AppLaunchMode
{
    Normal,
    BackgroundUpdate,
    SmokeTest,
    Sample,
}

public enum SignInOutcome
{
    Succeeded,
    Failed,
    Unauthorized,
    TwoStepRequired,
    Canceled,
}

public enum SignInFlow
{
    Password,
    Register,
    RestoreSession,
    Recovery,
}

public enum SignOutOutcome
{
    Succeeded,
    SessionExpired,
    Partial,
    Failed,
}

public enum ShareAction
{
    Created,
    Removed,
}

public enum ShareTarget
{
    File,
    Folder,
}

public enum FileRequestAction
{
    Created,
    Removed,
    Collected,
}

public enum RestoreSource
{
    Trash,
    Version,
    Undo,
}

public enum DeleteKind
{
    Trash,
    Permanent,
}

public enum SettingKey
{
    AutoDownloadUpdates,
    UpdateSource,
    SpeedAndBattery,
    FreeUpSpace,
    HiddenFolders,
    Retention,
    TwoStepAuth,
    Password,
    RecoveryKey,
    ServerAddress,
    FilesViewMode,
    VaultKeys,
    PhotoSearch,
}

public enum BackupAction
{
    Enabled,
    Disabled,
    RemovedMissing,
    KeptMissing,
}

public enum UpdateInstallStage
{
    Launched,
    DetectedOnStart,
}

public enum RetryOperation
{
    Transfer,
    Update,
    SyncCommand,
    Other,
}

public enum RetryReason
{
    UserRequested,
    Network,
    ServerError,
    Timeout,
    Other,
}

public enum OfflineOperation
{
    Auth,
    LoadFiles,
    Transfer,
    UpdateCheck,
    VaultRequest,
}

public enum FileSkipReason
{
    IgnoredPattern,
    InUse,
    ReparsePoint,
    OnlineOnly,
    Unreadable,
    Other,
}

public enum AppAction
{
    SignIn,
    Register,
    SignOut,
    RestoreSession,
    LoadFiles,
    Upload,
    Download,
    CreateFolder,
    Rename,
    Move,
    Delete,
    Restore,
    Share,
    FileRequest,
    SyncCommand,
    BackupCommand,
    Settings,
    Update,
    Import,
    Undo,
    OpenFolder,
    FilePicker,
    Other,
}

public enum UnhandledExceptionSource
{
    WinUiThread,
    AppDomain,
    UnobservedTask,
    Startup,
}

public enum SafeErrorCategory
{
    None,
    Unauthorized,
    Network,
    Timeout,
    ServerError,
    Crypto,
    Integrity,
    NotFound,
    Io,
    InvalidArgument,
    Canceled,
    Other,
}

/// <summary>One formatted event ready to be written to Windows Event Viewer.</summary>
public sealed record WindowsEventRecord(
    AppEventId EventId,
    AppEventLevel Level,
    string FormattedMessage);

/// <summary>Sink abstraction so tests can capture events or simulate Event Viewer write failures.</summary>
public interface IWindowsEventSink : IDisposable
{
    bool Write(WindowsEventRecord record);
}

/// <summary>
/// Writes directly to Windows Event Log via advapi32 RegisterEventSourceW / ReportEventW
/// without requiring administrator rights or HKLM registry writes.
/// </summary>
public sealed class Win32EventLogSink : IWindowsEventSink
{
    public const string SourceName = "OpsDeskDrive";

    private const ushort EventLogErrorType = 0x0001;
    private const ushort EventLogWarningType = 0x0002;
    private const ushort EventLogInformationType = 0x0004;
    private static readonly TimeSpan RetryRegisterCooldown = TimeSpan.FromSeconds(60);

    private readonly object _gate = new();
    private IntPtr _handle = IntPtr.Zero;
    private DateTimeOffset _nextRegisterAttempt = DateTimeOffset.MinValue;
    private bool _disposed;

    public bool Write(WindowsEventRecord record)
    {
        if (!OperatingSystem.IsWindows())
        {
            return false;
        }

        lock (_gate)
        {
            if (_disposed)
            {
                return false;
            }

            try
            {
                var handle = EnsureHandleLocked();
                if (handle == IntPtr.Zero)
                {
                    return false;
                }

                var (eventType, win32EventId) = record.Level switch
                {
                    // Set Severity (bits 31-30) and Customer bit (bit 29 = 0x20000000) so Event Viewer
                    // displays the lower 16-bit Event ID and never substitutes unrelated Win32 system
                    // error messages (e.g. 1001, 1201, 1301) that would hide our event text.
                    AppEventLevel.Error => (EventLogErrorType, 0xE000_0000u | ((uint)record.EventId & 0xFFFFu)),
                    AppEventLevel.Warning => (EventLogWarningType, 0xA000_0000u | ((uint)record.EventId & 0xFFFFu)),
                    _ => (EventLogInformationType, 0x6000_0000u | ((uint)record.EventId & 0xFFFFu)),
                };

                // Pass IntPtr.Zero for lpUserSid so Windows account SID/name is never attached.
                var strings = new[] { record.FormattedMessage };
                if (ReportEventW(
                    handle,
                    eventType,
                    0,
                    win32EventId,
                    IntPtr.Zero,
                    1,
                    0,
                    strings,
                    IntPtr.Zero))
                {
                    return true;
                }

                // Handle may have gone stale (for example if the EventLog service restarted).
                CloseHandleLocked();
                _nextRegisterAttempt = DateTimeOffset.UtcNow + RetryRegisterCooldown;
                return false;
            }
            catch
            {
                CloseHandleLocked();
                _nextRegisterAttempt = DateTimeOffset.UtcNow + RetryRegisterCooldown;
                return false;
            }
        }
    }

    private IntPtr EnsureHandleLocked()
    {
        if (_handle != IntPtr.Zero)
        {
            return _handle;
        }

        var now = DateTimeOffset.UtcNow;
        if (now < _nextRegisterAttempt)
        {
            return IntPtr.Zero;
        }

        _handle = RegisterEventSourceW(null, SourceName);
        if (_handle == IntPtr.Zero)
        {
            _nextRegisterAttempt = now + RetryRegisterCooldown;
        }
        return _handle;
    }

    private void CloseHandleLocked()
    {
        if (_handle != IntPtr.Zero)
        {
            try
            {
                _ = DeregisterEventSource(_handle);
            }
            catch
            {
                // Best effort.
            }
            _handle = IntPtr.Zero;
        }
    }

    public void Dispose()
    {
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }
            _disposed = true;
            CloseHandleLocked();
        }
    }

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr RegisterEventSourceW(string? lpUNCServerName, string lpSourceName);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool ReportEventW(
        IntPtr hEventLog,
        ushort wType,
        ushort wCategory,
        uint dwEventID,
        IntPtr lpUserSid,
        ushort wNumStrings,
        uint dwDataSize,
        [MarshalAs(UnmanagedType.LPArray, ArraySubType = UnmanagedType.LPWStr)] string[] lpStrings,
        IntPtr lpRawData);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool DeregisterEventSource(IntPtr hEventLog);
}

/// <summary>
/// Extracts strictly safe, privacy-preserving metadata from an Exception:
/// runtime CLR type name, HRESULT, typed HTTP status (if any), and our own method names only.
/// Never reads Exception.Message, StackTrace strings, FileName, Source, HelpLink, or Data.
/// </summary>
public sealed record SafeExceptionEntry(
    string TypeName,
    int HResult,
    int? HttpStatus,
    SafeErrorCategory Category,
    IReadOnlyList<string> OwnMethods);

public sealed record SafeExceptionSummary(
    SafeExceptionEntry Primary,
    IReadOnlyList<SafeExceptionEntry> InnerEntries);

public static class SafeExceptionInspector
{
    private const int MaxChainDepth = 5;
    private const int MaxMethodFrames = 6;
    private const string OwnNamespace = "OpsDeskDrive";

    public static SafeExceptionSummary Inspect(Exception exception)
    {
        var visited = new HashSet<Exception>(ReferenceEqualityComparer.Instance);
        var entries = new List<SafeExceptionEntry>(MaxChainDepth);
        var queue = new Queue<Exception>();
        queue.Enqueue(exception);
        visited.Add(exception);

        while (queue.Count > 0 && entries.Count < MaxChainDepth)
        {
            var current = queue.Dequeue();
            entries.Add(InspectSingle(current));

            if (current is AggregateException aggregate)
            {
                foreach (var inner in aggregate.InnerExceptions)
                {
                    if (inner is not null && visited.Add(inner))
                    {
                        queue.Enqueue(inner);
                    }
                }
            }
            else if (current.InnerException is { } inner && visited.Add(inner))
            {
                queue.Enqueue(inner);
            }
        }

        return new SafeExceptionSummary(
            entries[0],
            entries.Count > 1 ? entries.GetRange(1, entries.Count - 1) : Array.Empty<SafeExceptionEntry>());
    }

    public static bool IsOffline(Exception? exception)
    {
        if (exception is null)
        {
            return false;
        }

        var summary = Inspect(exception);
        if (summary.Primary.Category is SafeErrorCategory.Network or SafeErrorCategory.Timeout)
        {
            return true;
        }
        return summary.InnerEntries.Any(e => e.Category is SafeErrorCategory.Network or SafeErrorCategory.Timeout);
    }

    private static SafeExceptionEntry InspectSingle(Exception ex)
    {
        var typeName = FormatSafeTypeName(ex.GetType());
        var hresult = ex.HResult;
        var httpStatus = ExtractHttpStatus(ex);
        var category = Classify(ex, httpStatus);
        var methods = ExtractOwnMethods(ex);
        return new SafeExceptionEntry(typeName, hresult, httpStatus, category, methods);
    }

    private static int? ExtractHttpStatus(Exception ex)
    {
        if (ex is DriveException.Server server && server.status is >= 100 and <= 599)
        {
            return server.status;
        }
        if (ex is HttpRequestException http && http.StatusCode is { } code)
        {
            var numeric = (int)code;
            if (numeric is >= 100 and <= 599)
            {
                return numeric;
            }
        }
        return null;
    }

    private static SafeErrorCategory Classify(Exception ex, int? httpStatus) =>
        ex switch
        {
            DriveException.Unauthorized => SafeErrorCategory.Unauthorized,
            DriveException.Network => SafeErrorCategory.Network,
            DriveException.Server => SafeErrorCategory.ServerError,
            DriveException.Crypto => SafeErrorCategory.Crypto,
            DriveException.Integrity => SafeErrorCategory.Integrity,
            DriveException.NotFound => SafeErrorCategory.NotFound,
            DriveException.Io => SafeErrorCategory.Io,
            DriveException.InvalidArgument => SafeErrorCategory.InvalidArgument,
            DriveException.Cancelled => SafeErrorCategory.Canceled,
            HttpRequestException when httpStatus is not null => SafeErrorCategory.ServerError,
            HttpRequestException => SafeErrorCategory.Network,
            SocketException => SafeErrorCategory.Network,
            WebException => SafeErrorCategory.Network,
            TimeoutException => SafeErrorCategory.Timeout,
            OperationCanceledException => SafeErrorCategory.Canceled,
            IOException => SafeErrorCategory.Io,
            UnauthorizedAccessException => SafeErrorCategory.Unauthorized,
            ArgumentException => SafeErrorCategory.InvalidArgument,
            _ => SafeErrorCategory.Other,
        };

    private static IReadOnlyList<string> ExtractOwnMethods(Exception ex)
    {
        try
        {
            // fNeedFileInfo: false guarantees file paths and line info are never even requested.
            var trace = new StackTrace(ex, fNeedFileInfo: false);
            var frames = trace.GetFrames();
            if (frames is null || frames.Length == 0)
            {
                return Array.Empty<string>();
            }

            var methods = new List<string>(MaxMethodFrames);
            foreach (var frame in frames)
            {
                if (methods.Count >= MaxMethodFrames)
                {
                    break;
                }

                var method = frame.GetMethod();
                if (method is null)
                {
                    continue;
                }

                var formatted = FormatOwnMethod(method);
                if (formatted is null)
                {
                    continue;
                }

                if (methods.Count == 0 || !string.Equals(methods[^1], formatted, StringComparison.Ordinal))
                {
                    methods.Add(formatted);
                }
            }
            return methods;
        }
        catch
        {
            return Array.Empty<string>();
        }
    }

    private static string? FormatOwnMethod(MethodBase method)
    {
        var declaring = method.DeclaringType;
        if (declaring is null)
        {
            return null;
        }

        var ns = declaring.Namespace;
        if (ns is null ||
            (!string.Equals(ns, OwnNamespace, StringComparison.Ordinal) &&
             !ns.StartsWith(OwnNamespace + ".", StringComparison.Ordinal)))
        {
            return null;
        }

        var typeName = declaring.Name;
        var methodName = method.Name;

        // Unwrap compiler-generated async/iterator state machines: MainWindow+<OnAuthSubmitClick>d__42.MoveNext
        if (typeName.StartsWith('<') && declaring.DeclaringType is { } owner)
        {
            var close = typeName.IndexOf('>');
            if (close > 1)
            {
                typeName = owner.Name;
                methodName = typeName.Length > 0 ? declaring.Name[1..close] : methodName;
            }
        }
        else if (methodName.StartsWith('<'))
        {
            var close = methodName.IndexOf('>');
            if (close > 1)
            {
                methodName = methodName[1..close];
            }
        }

        var cleanType = SanitizeIdentifier(typeName);
        var cleanMethod = SanitizeIdentifier(methodName);
        if (cleanType.Length == 0 || cleanMethod.Length == 0)
        {
            return null;
        }

        return $"{cleanType}.{cleanMethod}";
    }

    private static string FormatSafeTypeName(Type type)
    {
        var parts = new Stack<string>();
        var current = type;
        while (current is not null)
        {
            var name = current.Name;
            var tick = name.IndexOf('`');
            if (tick > 0)
            {
                name = name[..tick];
            }
            parts.Push(SanitizeIdentifier(name));
            current = current.DeclaringType;
        }

        var joined = string.Join('+', parts);
        var ns = type.Namespace;
        if (!string.IsNullOrEmpty(ns))
        {
            var cleanNs = SanitizeIdentifier(ns);
            if (cleanNs.Length > 0)
            {
                return $"{cleanNs}.{joined}";
            }
        }
        return joined.Length > 0 ? joined : "Exception";
    }

    private static string SanitizeIdentifier(string raw)
    {
        var sb = new StringBuilder(raw.Length);
        foreach (var ch in raw)
        {
            if (char.IsAsciiLetterOrDigit(ch) || ch is '_' or '.' or '+')
            {
                sb.Append(ch);
            }
        }
        return sb.ToString();
    }
}

/// <summary>
/// Privacy-enforcing Windows Event Viewer logger for OpsDesk Drive.
/// Accepts only fixed event IDs and typed safe fields (enums, numbers, safe exception metadata).
/// No method accepts free-form text or exception message strings.
/// </summary>
public sealed class AppEventLogger : IDisposable
{
    private const int MaxQueueSize = 256;
    private static readonly TimeSpan DefaultCoalesceWindow = TimeSpan.FromSeconds(5);

    private readonly IWindowsEventSink _sink;
    private readonly bool _ownsSink;
    private readonly string _version;
    private readonly string _runId;
    private readonly TimeSpan _coalesceWindow;
    private readonly bool _synchronous;

    private readonly object _dedupGate = new();
    private readonly ConditionalWeakTable<Exception, object> _loggedUnhandled = new();

    private readonly object _queueGate = new();
    private readonly Queue<PendingEntry> _immediateQueue = new();
    private readonly Dictionary<GroupKey, CoalescedBucket> _buckets = new();
    private readonly AutoResetEvent _signal = new(false);
    private readonly Thread? _worker;
    private bool _disposed;

    public AppEventLogger(
        IWindowsEventSink sink,
        bool ownsSink = true,
        TimeSpan? coalesceWindow = null,
        string? appVersion = null,
        string? runId = null,
        bool synchronous = false)
    {
        _sink = sink;
        _ownsSink = ownsSink;
        _coalesceWindow = coalesceWindow ?? DefaultCoalesceWindow;
        _version = SanitizeVersion(appVersion ?? AutoUpdateService.GetCurrentVersionString());
        _runId = SanitizeRunId(runId ?? GenerateRunId());
        _synchronous = synchronous;

        if (!_synchronous)
        {
            _worker = new Thread(WorkerLoop)
            {
                Name = "OpsDeskDrive.EventLog",
                IsBackground = true,
            };
            _worker.Start();
        }
    }

    public string RunId => _runId;
    public string AppVersion => _version;

    // -------------------------------------------------------------------------
    // Information events
    // -------------------------------------------------------------------------

    public void LogAppStarted(AppPackageMode packageMode, AppLaunchMode launchMode) =>
        EnqueueImmediate(
            AppEventId.AppStarted,
            AppEventLevel.Information,
            "Application started.",
            $"packaged={Token(packageMode)} mode={Token(launchMode)}");

    public void LogAppStopped(long uptimeMs)
    {
        Flush(TimeSpan.FromMilliseconds(500));
        WriteDirect(
            AppEventId.AppStopped,
            AppEventLevel.Information,
            "Application stopped.",
            $"uptime_ms={ClampNonNegative(uptimeMs)}");
    }

    public void LogSignInResult(
        SignInOutcome outcome,
        SignInFlow flow,
        Exception? exception = null)
    {
        var details = new StringBuilder();
        details.Append("outcome=").Append(Token(outcome));
        details.Append(" flow=").Append(Token(flow));
        AppendOptionalExceptionSummary(details, exception);
        var level = outcome is SignInOutcome.Failed ? AppEventLevel.Error : AppEventLevel.Information;
        EnqueueImmediate(
            AppEventId.SignInResult,
            level,
            "Sign-in completed.",
            details.ToString());
    }

    public void LogSignOutResult(SignOutOutcome outcome, Exception? exception = null)
    {
        var details = new StringBuilder();
        details.Append("outcome=").Append(Token(outcome));
        AppendOptionalExceptionSummary(details, exception);
        EnqueueImmediate(
            AppEventId.SignOutResult,
            AppEventLevel.Information,
            "Sign-out completed.",
            details.ToString());
    }

    public void LogUploadsFinished(int succeeded, int failed, int canceled, long durationMs) =>
        EnqueueTransferBatch(
            AppEventId.UploadsFinished,
            "Uploads finished.",
            succeeded,
            failed,
            canceled,
            durationMs);

    public void LogDownloadsFinished(int succeeded, int failed, int canceled, long durationMs) =>
        EnqueueTransferBatch(
            AppEventId.DownloadsFinished,
            "Downloads finished.",
            succeeded,
            failed,
            canceled,
            durationMs);

    public void LogShareChanged(ShareAction action, ShareTarget target, bool hasExpiry = false, bool hasPassword = false) =>
        EnqueueImmediate(
            AppEventId.ShareChanged,
            AppEventLevel.Information,
            action == ShareAction.Created ? "Share link created." : "Share link removed.",
            $"action={Token(action)} target={Token(target)} has_expiry={BoolToken(hasExpiry)} has_password={BoolToken(hasPassword)}");

    public void LogFileRequestChanged(FileRequestAction action, int count = 1) =>
        EnqueueImmediate(
            AppEventId.FileRequestChanged,
            AppEventLevel.Information,
            action switch
            {
                FileRequestAction.Created => "File request created.",
                FileRequestAction.Removed => "File request removed.",
                _ => "File request uploads collected.",
            },
            $"action={Token(action)} count={ClampNonNegative(count)}");

    public void LogItemRestored(RestoreSource source, int count = 1) =>
        EnqueueImmediate(
            AppEventId.ItemRestored,
            AppEventLevel.Information,
            "Item restored.",
            $"source={Token(source)} count={ClampNonNegative(count)}");

    public void LogItemDeleted(DeleteKind kind, int count = 1) =>
        EnqueueImmediate(
            AppEventId.ItemDeleted,
            AppEventLevel.Information,
            kind == DeleteKind.Permanent ? "Item deleted permanently." : "Item moved to trash.",
            $"kind={Token(kind)} count={ClampNonNegative(count)}");

    public void LogSettingChanged(SettingKey setting) =>
        EnqueueImmediate(
            AppEventId.SettingChanged,
            AppEventLevel.Information,
            "Setting changed.",
            $"setting={Token(setting)}");

    public void LogBackupStateChanged(BackupAction action, int activeFolders = 0) =>
        EnqueueImmediate(
            AppEventId.BackupStateChanged,
            AppEventLevel.Information,
            "Backup setting changed.",
            $"action={Token(action)} active_folders={ClampNonNegative(activeFolders)}");

    public void LogUpdateInstalled(UpdateInstallStage stage, bool previousVersionRecorded) =>
        EnqueueImmediate(
            AppEventId.UpdateInstalled,
            AppEventLevel.Information,
            stage == UpdateInstallStage.Launched ? "Update installer launched." : "Updated version started.",
            $"stage={Token(stage)} previous_recorded={BoolToken(previousVersionRecorded)}");

    // -------------------------------------------------------------------------
    // Warning events
    // -------------------------------------------------------------------------

    public void LogOperationRetried(RetryOperation operation, RetryReason reason, int count = 1, int? httpStatus = null)
    {
        var safeStatus = ValidateHttpStatus(httpStatus);
        var key = new GroupKey(AppEventId.OperationRetried, $"{Token(operation)}|{Token(reason)}|{safeStatus}");
        var detailsPrefix = safeStatus is { } s
            ? $"operation={Token(operation)} reason={Token(reason)} http_status={s}"
            : $"operation={Token(operation)} reason={Token(reason)}";
        EnqueueGrouped(
            key,
            AppEventLevel.Warning,
            "Operation retried.",
            detailsPrefix,
            count: ClampPositive(count));
    }

    public void LogOfflineDetected(OfflineOperation operation, int count = 1)
    {
        var key = new GroupKey(AppEventId.OfflineDetected, Token(operation));
        EnqueueGrouped(
            key,
            AppEventLevel.Warning,
            "Offline or network unreachable.",
            $"operation={Token(operation)}",
            count: ClampPositive(count));
    }

    public void LogFileSkipped(FileSkipReason reason, int count = 1)
    {
        var key = new GroupKey(AppEventId.FileSkipped, Token(reason));
        EnqueueGrouped(
            key,
            AppEventLevel.Warning,
            "File skipped.",
            $"reason={Token(reason)}",
            count: ClampPositive(count));
    }

    // -------------------------------------------------------------------------
    // Error events
    // -------------------------------------------------------------------------

    public void LogActionFailed(AppAction action, Exception? exception = null, int? httpStatus = null)
    {
        var summary = exception is not null ? SafeExceptionInspector.Inspect(exception) : null;
        var resolvedStatus = ValidateHttpStatus(httpStatus) ?? summary?.Primary.HttpStatus;
        var category = summary?.Primary.Category ?? SafeErrorCategory.Other;
        var typeName = summary?.Primary.TypeName ?? "None";
        var hresult = summary?.Primary.HResult;
        var methods = summary is not null && summary.Primary.OwnMethods.Count > 0
            ? string.Join("<-", summary.Primary.OwnMethods)
            : null;

        var details = new StringBuilder();
        details.Append("action=").Append(Token(action));
        details.Append(" error_kind=").Append(Token(category));
        if (summary is not null)
        {
            details.Append(" exception_type=").Append(typeName);
            details.Append(" hresult=0x").Append(hresult!.Value.ToString("X8"));
        }
        if (resolvedStatus is { } status)
        {
            details.Append(" http_status=").Append(status);
        }
        if (methods is not null)
        {
            details.Append(" methods=").Append(methods);
        }
        if (summary is { InnerEntries.Count: > 0 })
        {
            details.Append(" inner_count=").Append(summary.InnerEntries.Count);
            details.Append(" inner_types=").Append(string.Join(',', summary.InnerEntries.Select(e => e.TypeName)));
        }

        var key = new GroupKey(
            AppEventId.ActionFailed,
            $"{Token(action)}|{Token(category)}|{typeName}|{resolvedStatus}");
        EnqueueGrouped(
            key,
            AppEventLevel.Error,
            "Action failed.",
            details.ToString(),
            count: 1);
    }

    /// <summary>
    /// Logs an unhandled exception once per Exception instance (deduplicated by reference identity).
    /// Nested exceptions are summarized into the same single event.
    /// Written synchronously so fatal crashes are not lost on process exit.
    /// </summary>
    public bool LogUnhandledException(UnhandledExceptionSource source, Exception exception)
    {
        if (exception is null)
        {
            return false;
        }

        if (!TryMarkUnhandledLogged(exception))
        {
            return false;
        }

        var summary = SafeExceptionInspector.Inspect(exception);
        var details = new StringBuilder();
        details.Append("source=").Append(Token(source));
        details.Append(" exception_type=").Append(summary.Primary.TypeName);
        details.Append(" hresult=0x").Append(summary.Primary.HResult.ToString("X8"));
        if (summary.Primary.HttpStatus is { } status)
        {
            details.Append(" http_status=").Append(status);
        }
        if (summary.Primary.OwnMethods.Count > 0)
        {
            details.Append(" methods=").Append(string.Join("<-", summary.Primary.OwnMethods));
        }
        details.Append(" inner_count=").Append(summary.InnerEntries.Count);
        for (var i = 0; i < summary.InnerEntries.Count; i++)
        {
            var inner = summary.InnerEntries[i];
            details.Append(" inner").Append(i + 1).Append("_type=").Append(inner.TypeName);
            details.Append(" inner").Append(i + 1).Append("_hresult=0x").Append(inner.HResult.ToString("X8"));
            if (inner.HttpStatus is { } innerStatus)
            {
                details.Append(" inner").Append(i + 1).Append("_http_status=").Append(innerStatus);
            }
            if (inner.OwnMethods.Count > 0)
            {
                details.Append(" inner").Append(i + 1).Append("_methods=").Append(string.Join("<-", inner.OwnMethods));
            }
        }

        WriteDirect(
            AppEventId.UnhandledException,
            AppEventLevel.Error,
            "Unhandled exception.",
            details.ToString());
        return true;
    }

    /// <summary>Flushes all queued and coalesced events synchronously.</summary>
    public void Flush(TimeSpan? timeout = null)
    {
        List<WindowsEventRecord> toWrite;
        lock (_queueGate)
        {
            toWrite = DrainAllLocked(forceBuckets: true);
        }

        var deadline = timeout.HasValue ? DateTimeOffset.UtcNow + timeout.Value : (DateTimeOffset?)null;
        foreach (var record in toWrite)
        {
            if (deadline.HasValue && DateTimeOffset.UtcNow > deadline.Value)
            {
                break;
            }
            SafeWrite(record);
        }
    }

    public void Dispose()
    {
        lock (_queueGate)
        {
            if (_disposed)
            {
                return;
            }
            _disposed = true;
        }

        try
        {
            _signal.Set();
            _worker?.Join(TimeSpan.FromMilliseconds(500));
            Flush(TimeSpan.FromMilliseconds(500));
        }
        catch
        {
            // Never throw on shutdown.
        }
        finally
        {
            _signal.Dispose();
            if (_ownsSink)
            {
                try
                {
                    _sink.Dispose();
                }
                catch
                {
                    // Never throw on shutdown.
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Internal queueing and coalescing
    // -------------------------------------------------------------------------

    private bool TryMarkUnhandledLogged(Exception exception)
    {
        lock (_dedupGate)
        {
            if (_loggedUnhandled.TryGetValue(exception, out _))
            {
                return false;
            }

            _loggedUnhandled.Add(exception, new object());
            // Also mark wrapped inner exceptions so rethrowing an inner exception does not double-log.
            var inner = exception.InnerException;
            var depth = 0;
            while (inner is not null && depth < 5)
            {
                if (!_loggedUnhandled.TryGetValue(inner, out _))
                {
                    _loggedUnhandled.Add(inner, new object());
                }
                inner = inner.InnerException;
                depth++;
            }
            return true;
        }
    }

    private void EnqueueTransferBatch(
        AppEventId eventId,
        string fixedMessage,
        int succeeded,
        int failed,
        int canceled,
        long durationMs)
    {
        var safeSucceeded = ClampNonNegative(succeeded);
        var safeFailed = ClampNonNegative(failed);
        var safeCanceled = ClampNonNegative(canceled);
        var safeDuration = ClampNonNegative(durationMs);
        if (safeSucceeded == 0 && safeFailed == 0 && safeCanceled == 0)
        {
            return;
        }

        var key = new GroupKey(eventId, "batch");
        lock (_queueGate)
        {
            if (_disposed)
            {
                return;
            }

            if (_buckets.TryGetValue(key, out var existing))
            {
                existing.Succeeded = SaturatingAdd(existing.Succeeded, safeSucceeded);
                existing.Failed = SaturatingAdd(existing.Failed, safeFailed);
                existing.Canceled = SaturatingAdd(existing.Canceled, safeCanceled);
                existing.DurationMs = SaturatingAdd(existing.DurationMs, safeDuration);
            }
            else
            {
                if (_buckets.Count >= MaxQueueSize)
                {
                    return;
                }
                _buckets[key] = new CoalescedBucket(
                    eventId,
                    AppEventLevel.Information,
                    fixedMessage,
                    detailsPrefix: string.Empty,
                    isTransferBatch: true,
                    createdAt: DateTimeOffset.UtcNow)
                {
                    Succeeded = safeSucceeded,
                    Failed = safeFailed,
                    Canceled = safeCanceled,
                    DurationMs = safeDuration,
                };
            }
        }

        if (_synchronous && _coalesceWindow <= TimeSpan.Zero)
        {
            Flush();
        }
        else if (!_synchronous)
        {
            _signal.Set();
        }
    }

    private void EnqueueGrouped(
        GroupKey key,
        AppEventLevel level,
        string fixedMessage,
        string detailsPrefix,
        int count)
    {
        lock (_queueGate)
        {
            if (_disposed)
            {
                return;
            }

            if (_buckets.TryGetValue(key, out var existing))
            {
                existing.Count = SaturatingAdd(existing.Count, count);
            }
            else
            {
                if (_buckets.Count >= MaxQueueSize)
                {
                    return;
                }
                _buckets[key] = new CoalescedBucket(
                    key.EventId,
                    level,
                    fixedMessage,
                    detailsPrefix,
                    isTransferBatch: false,
                    createdAt: DateTimeOffset.UtcNow)
                {
                    Count = count,
                };
            }
        }

        if (_synchronous && _coalesceWindow <= TimeSpan.Zero)
        {
            Flush();
        }
        else if (!_synchronous)
        {
            _signal.Set();
        }
    }

    private void EnqueueImmediate(AppEventId eventId, AppEventLevel level, string fixedMessage, string details)
    {
        var record = BuildRecord(eventId, level, fixedMessage, details);
        if (_synchronous)
        {
            SafeWrite(record);
            return;
        }

        lock (_queueGate)
        {
            if (_disposed)
            {
                return;
            }

            if (_immediateQueue.Count >= MaxQueueSize)
            {
                _immediateQueue.Dequeue();
            }
            _immediateQueue.Enqueue(new PendingEntry(record));
        }

        _signal.Set();
    }

    private void WriteDirect(AppEventId eventId, AppEventLevel level, string fixedMessage, string details)
    {
        SafeWrite(BuildRecord(eventId, level, fixedMessage, details));
    }

    private void WorkerLoop()
    {
        while (true)
        {
            List<WindowsEventRecord> ready;
            bool stopping;
            int waitMs;

            lock (_queueGate)
            {
                stopping = _disposed;
                ready = DrainAllLocked(forceBuckets: stopping);
                waitMs = ComputeWaitMsLocked();
            }

            foreach (var record in ready)
            {
                SafeWrite(record);
            }

            if (stopping)
            {
                return;
            }

            try
            {
                _signal.WaitOne(waitMs);
            }
            catch (ObjectDisposedException)
            {
                return;
            }
        }
    }

    private int ComputeWaitMsLocked()
    {
        if (_immediateQueue.Count > 0)
        {
            return 0;
        }
        if (_buckets.Count == 0)
        {
            return 5_000;
        }

        var now = DateTimeOffset.UtcNow;
        var earliest = DateTimeOffset.MaxValue;
        foreach (var bucket in _buckets.Values)
        {
            var due = bucket.CreatedAt + _coalesceWindow;
            if (due < earliest)
            {
                earliest = due;
            }
        }

        var remaining = (int)Math.Ceiling((earliest - now).TotalMilliseconds);
        return Math.Clamp(remaining, 10, 5_000);
    }

    private List<WindowsEventRecord> DrainAllLocked(bool forceBuckets)
    {
        var output = new List<WindowsEventRecord>();
        while (_immediateQueue.Count > 0)
        {
            output.Add(_immediateQueue.Dequeue().Record);
        }

        if (_buckets.Count > 0)
        {
            var now = DateTimeOffset.UtcNow;
            List<GroupKey>? expired = null;
            foreach (var (key, bucket) in _buckets)
            {
                if (forceBuckets || now - bucket.CreatedAt >= _coalesceWindow)
                {
                    expired ??= new List<GroupKey>();
                    expired.Add(key);
                }
            }

            if (expired is not null)
            {
                foreach (var key in expired)
                {
                    var bucket = _buckets[key];
                    _buckets.Remove(key);
                    output.Add(FormatBucket(bucket));
                }
            }
        }

        return output;
    }

    private WindowsEventRecord FormatBucket(CoalescedBucket bucket)
    {
        var details = bucket.IsTransferBatch
            ? $"succeeded={bucket.Succeeded} failed={bucket.Failed} canceled={bucket.Canceled} duration_ms={bucket.DurationMs}"
            : $"{bucket.DetailsPrefix} count={bucket.Count}";
        return BuildRecord(bucket.EventId, bucket.Level, bucket.FixedMessage, details);
    }

    private WindowsEventRecord BuildRecord(
        AppEventId eventId,
        AppEventLevel level,
        string fixedMessage,
        string details)
    {
        var text = new StringBuilder(256);
        text.AppendLine("OpsDesk Drive event");
        text.Append("event=").Append(eventId).Append(" (").Append((uint)eventId).AppendLine(")");
        text.Append("level=").AppendLine(level.ToString());
        text.Append("component=app").AppendLine();
        text.Append("version=").AppendLine(_version);
        text.Append("run=").AppendLine(_runId);
        text.Append("message=").AppendLine(fixedMessage);
        if (details.Length > 0)
        {
            text.Append(details);
        }

        return new WindowsEventRecord(eventId, level, text.ToString());
    }

    private void SafeWrite(WindowsEventRecord record)
    {
        try
        {
            _ = _sink.Write(record);
        }
        catch
        {
            // Logging must never crash or throw into the app.
        }
    }

    private static void AppendOptionalExceptionSummary(StringBuilder details, Exception? exception)
    {
        if (exception is null)
        {
            return;
        }
        var summary = SafeExceptionInspector.Inspect(exception);
        details.Append(" error_kind=").Append(Token(summary.Primary.Category));
        details.Append(" exception_type=").Append(summary.Primary.TypeName);
        details.Append(" hresult=0x").Append(summary.Primary.HResult.ToString("X8"));
        if (summary.Primary.HttpStatus is { } status)
        {
            details.Append(" http_status=").Append(status);
        }
    }

    private static string Token<TEnum>(TEnum value) where TEnum : struct, Enum
    {
        var raw = value.ToString();
        var sb = new StringBuilder(raw.Length + 4);
        for (var i = 0; i < raw.Length; i++)
        {
            var ch = raw[i];
            if (char.IsUpper(ch) && i > 0)
            {
                sb.Append('_');
            }
            sb.Append(char.ToLowerInvariant(ch));
        }
        return sb.ToString();
    }

    private static string BoolToken(bool value) => value ? "true" : "false";

    private static int ClampNonNegative(int value) => value < 0 ? 0 : value;

    private static long ClampNonNegative(long value) => value < 0 ? 0 : value;

    private static int ClampPositive(int value) => value < 1 ? 1 : value;

    private static int SaturatingAdd(int a, int b) =>
        a > int.MaxValue - b ? int.MaxValue : a + b;

    private static long SaturatingAdd(long a, long b) =>
        a > long.MaxValue - b ? long.MaxValue : a + b;

    private static int? ValidateHttpStatus(int? status) =>
        status is >= 100 and <= 599 ? status : null;

    private static string GenerateRunId()
    {
        Span<byte> bytes = stackalloc byte[8];
        RandomNumberGenerator.Fill(bytes);
        return Convert.ToHexString(bytes).ToLowerInvariant();
    }

    private static string SanitizeVersion(string raw)
    {
        var sb = new StringBuilder(16);
        foreach (var ch in raw)
        {
            if (char.IsAsciiDigit(ch) || ch is '.' or 'v' or 'V')
            {
                sb.Append(char.ToLowerInvariant(ch));
            }
        }
        return sb.Length > 0 ? sb.ToString() : "v0.0.0";
    }

    private static string SanitizeRunId(string raw)
    {
        var sb = new StringBuilder(16);
        foreach (var ch in raw)
        {
            if (char.IsAsciiHexDigit(ch) && sb.Length < 32)
            {
                sb.Append(char.ToLowerInvariant(ch));
            }
        }
        return sb.Length > 0 ? sb.ToString() : GenerateRunId();
    }

    private readonly record struct GroupKey(AppEventId EventId, string Discriminator);

    private readonly record struct PendingEntry(WindowsEventRecord Record);

    private sealed class CoalescedBucket
    {
        public CoalescedBucket(
            AppEventId eventId,
            AppEventLevel level,
            string fixedMessage,
            string detailsPrefix,
            bool isTransferBatch,
            DateTimeOffset createdAt)
        {
            EventId = eventId;
            Level = level;
            FixedMessage = fixedMessage;
            DetailsPrefix = detailsPrefix;
            IsTransferBatch = isTransferBatch;
            CreatedAt = createdAt;
        }

        public AppEventId EventId { get; }
        public AppEventLevel Level { get; }
        public string FixedMessage { get; }
        public string DetailsPrefix { get; }
        public bool IsTransferBatch { get; }
        public DateTimeOffset CreatedAt { get; }
        public int Count { get; set; }
        public int Succeeded { get; set; }
        public int Failed { get; set; }
        public int Canceled { get; set; }
        public long DurationMs { get; set; }
    }
}

/// <summary>
/// Process-wide singleton facade for Windows Event Viewer logging in OpsDeskDrive.
/// </summary>
public static class AppEventLog
{
    private static readonly Stopwatch Uptime = Stopwatch.StartNew();
    private static readonly AppEventLogger DefaultInstance = new(new Win32EventLogSink());

    public static AppEventLogger Current => DefaultInstance;

    public static long UptimeMs => Uptime.ElapsedMilliseconds;

    public static void LogActionErrorOrOffline(
        AppAction action,
        OfflineOperation offlineOperation,
        Exception exception,
        int? httpStatus = null)
    {
        if (SafeExceptionInspector.IsOffline(exception))
        {
            Current.LogOfflineDetected(offlineOperation);
        }
        Current.LogActionFailed(action, exception, httpStatus);
    }

    public static void Shutdown()
    {
        Current.LogAppStopped(UptimeMs);
        Current.Dispose();
    }
}
