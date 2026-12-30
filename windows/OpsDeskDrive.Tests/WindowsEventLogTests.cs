using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Reflection;
using System.Runtime.CompilerServices;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public sealed class WindowsEventLogTests
{
    private static readonly string[] FakeCanaries =
    [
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
        "CANARY_DEVICE_LAPTOP",
    ];

    private static string CombinedCanaryPayload =>
        "file=CANARY_SECRET_REPORT_2026.docx " +
        @"path=C:\Users\CANARY_WINUSER\OpsDesk Drive\CANARY_SECRET_FOLDER\CANARY_SECRET_REPORT_2026.docx " +
        "email=canary.alice@secret-corp.example " +
        "server=https://canary-vault.internal.example:8443 ip=203.0.113.77 " +
        "token=CANARY_TOKEN_eyJhbGciOiJIUzI1NiJ9_9876543210 " +
        "link=https://canary-vault.internal.example/s/CANARY_SHARE_ID_9999#CANARY_KEY_MATERIAL_ABCD " +
        "password=CANARY_PASSWORD_99! node=CANARY_NODE_UUID_11111111 " +
        "search=CANARY_SEARCH_QUERY reply=CANARY_SERVER_REPLY_BODY device=CANARY_DEVICE_LAPTOP";

    [Fact]
    public void LoggerApiHasNoFreeTextParameters()
    {
        var logMethods = typeof(AppEventLogger)
            .GetMethods(BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly)
            .Where(m => m.Name.StartsWith("Log", StringComparison.Ordinal))
            .ToList();

        Assert.NotEmpty(logMethods);
        foreach (var method in logMethods)
        {
            foreach (var param in method.GetParameters())
            {
                var pType = Nullable.GetUnderlyingType(param.ParameterType) ?? param.ParameterType;
                var allowed = pType.IsEnum ||
                              pType == typeof(int) ||
                              pType == typeof(long) ||
                              pType == typeof(bool) ||
                              pType == typeof(Exception);
                Assert.True(
                    allowed,
                    $"Method {method.Name} parameter '{param.Name}' has disallowed type {param.ParameterType.Name}.");
            }
        }
    }

    [Fact]
    public void EveryEventWithMarkedFakeDataLeaksNothing()
    {
        var sink = new CapturingSink();
        using var logger = new AppEventLogger(
            sink,
            ownsSink: false,
            coalesceWindow: TimeSpan.Zero,
            appVersion: "v0.1.9",
            runId: "abcdef0123456789",
            synchronous: true);

        var serverEx = ThrowAndCatch(() => new DriveException.Server(503, CombinedCanaryPayload));
        var networkEx = ThrowAndCatch(() => new DriveException.Network(CombinedCanaryPayload));
        var authEx = ThrowAndCatch(() => new DriveException.Unauthorized(CombinedCanaryPayload));
        var fileEx = ThrowAndCatch(() =>
        {
            var ex = new FileNotFoundException(
                CombinedCanaryPayload,
                @"C:\Users\CANARY_WINUSER\OpsDesk Drive\CANARY_SECRET_FOLDER\CANARY_SECRET_REPORT_2026.docx");
            ex.Source = "CANARY_DEVICE_LAPTOP";
            ex.HelpLink = "https://canary-vault.internal.example/help";
            ex.Data["token"] = "CANARY_TOKEN_eyJhbGciOiJIUzI1NiJ9_9876543210";
            return ex;
        });
        var nestedEx = ThrowAndCatch(() => new InvalidOperationException(CombinedCanaryPayload, fileEx));

        // Information events
        logger.LogAppStarted(AppPackageMode.Store, AppLaunchMode.Normal);
        logger.LogSignInResult(SignInOutcome.Succeeded, SignInFlow.Password);
        logger.LogSignInResult(SignInOutcome.Unauthorized, SignInFlow.RestoreSession, authEx);
        logger.LogSignInResult(SignInOutcome.Failed, SignInFlow.Register, serverEx);
        logger.LogSignOutResult(SignOutOutcome.Succeeded);
        logger.LogSignOutResult(SignOutOutcome.Partial, networkEx);
        logger.LogUploadsFinished(succeeded: 12, failed: 1, canceled: 2, durationMs: 4321);
        logger.LogDownloadsFinished(succeeded: 7, failed: 0, canceled: 1, durationMs: 1234);
        logger.LogShareChanged(ShareAction.Created, ShareTarget.File, hasExpiry: true, hasPassword: true);
        logger.LogShareChanged(ShareAction.Removed, ShareTarget.Folder);
        logger.LogFileRequestChanged(FileRequestAction.Created, 1);
        logger.LogFileRequestChanged(FileRequestAction.Collected, 4);
        logger.LogFileRequestChanged(FileRequestAction.Removed, 1);
        logger.LogItemRestored(RestoreSource.Trash, 2);
        logger.LogItemDeleted(DeleteKind.Trash, 3);
        logger.LogItemDeleted(DeleteKind.Permanent, 1);
        foreach (var setting in Enum.GetValues<SettingKey>())
        {
            logger.LogSettingChanged(setting);
        }
        logger.LogBackupStateChanged(BackupAction.Enabled, activeFolders: 2);
        logger.LogBackupStateChanged(BackupAction.Disabled, activeFolders: 1);
        logger.LogUpdateInstalled(UpdateInstallStage.Launched, previousVersionRecorded: true);
        logger.LogUpdateInstalled(UpdateInstallStage.DetectedOnStart, previousVersionRecorded: true);

        // Warning events
        logger.LogOperationRetried(RetryOperation.Transfer, RetryReason.ServerError, count: 2, httpStatus: 503);
        logger.LogOfflineDetected(OfflineOperation.Auth, count: 1);
        logger.LogFileSkipped(FileSkipReason.ReparsePoint, count: 3);

        // Error events
        logger.LogActionFailed(AppAction.Upload, serverEx);
        logger.LogActionFailed(AppAction.Download, fileEx);
        logger.LogUnhandledException(UnhandledExceptionSource.WinUiThread, nestedEx);

        logger.LogAppStopped(uptimeMs: 9876);

        var expectedIds = new[]
        {
            AppEventId.AppStarted,
            AppEventId.AppStopped,
            AppEventId.SignInResult,
            AppEventId.SignOutResult,
            AppEventId.UploadsFinished,
            AppEventId.DownloadsFinished,
            AppEventId.ShareChanged,
            AppEventId.FileRequestChanged,
            AppEventId.ItemRestored,
            AppEventId.ItemDeleted,
            AppEventId.SettingChanged,
            AppEventId.BackupStateChanged,
            AppEventId.UpdateInstalled,
            AppEventId.OperationRetried,
            AppEventId.OfflineDetected,
            AppEventId.FileSkipped,
            AppEventId.ActionFailed,
            AppEventId.UnhandledException,
        };

        var emittedIds = sink.Records.Select(r => r.EventId).ToHashSet();
        foreach (var id in expectedIds)
        {
            Assert.Contains(id, emittedIds);
        }

        // Prove NO canary appears in ANY logged entry, and NO file path pattern appears.
        foreach (var record in sink.Records)
        {
            foreach (var canary in FakeCanaries)
            {
                Assert.DoesNotContain(canary, record.FormattedMessage, StringComparison.OrdinalIgnoreCase);
            }
            Assert.DoesNotContain(@"C:\", record.FormattedMessage, StringComparison.OrdinalIgnoreCase);
            Assert.DoesNotContain(".cs:line", record.FormattedMessage, StringComparison.OrdinalIgnoreCase);
            Assert.Contains("component=app", record.FormattedMessage, StringComparison.Ordinal);
            Assert.Contains("version=v0.1.9", record.FormattedMessage, StringComparison.Ordinal);
            Assert.Contains("run=abcdef0123456789", record.FormattedMessage, StringComparison.Ordinal);
        }

        // Verify allowed safe metadata IS preserved on errors.
        var serverFailure = sink.Records.First(r => r.EventId == AppEventId.ActionFailed && r.FormattedMessage.Contains("action=upload"));
        Assert.Contains("http_status=503", serverFailure.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("DriveException+Server", serverFailure.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("hresult=0x", serverFailure.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("WindowsEventLogTests.ThrowAndCatch", serverFailure.FormattedMessage, StringComparison.Ordinal);
    }

    [Fact]
    public void SingleAndNestedExceptionsAreEachLoggedOnce()
    {
        var sink = new CapturingSink();
        using var logger = new AppEventLogger(
            sink,
            ownsSink: false,
            coalesceWindow: TimeSpan.Zero,
            synchronous: true);

        // Single exception bubbling through WinUI handler and then AppDomain handler -> logged once.
        var single = ThrowAndCatch(() => new InvalidOperationException(CombinedCanaryPayload));
        Assert.True(logger.LogUnhandledException(UnhandledExceptionSource.WinUiThread, single));
        Assert.False(logger.LogUnhandledException(UnhandledExceptionSource.AppDomain, single));
        Assert.Single(sink.Records);
        Assert.Equal(AppEventId.UnhandledException, sink.Records[0].EventId);
        Assert.Contains("inner_count=0", sink.Records[0].FormattedMessage, StringComparison.Ordinal);

        // Nested exception -> logged once with inner chain summarized, and re-logging outer or inner is ignored.
        var inner = ThrowAndCatch(() => new IOException(CombinedCanaryPayload));
        var nested = ThrowAndCatch(() => new InvalidOperationException(CombinedCanaryPayload, inner));
        Assert.True(logger.LogUnhandledException(UnhandledExceptionSource.Startup, nested));
        Assert.False(logger.LogUnhandledException(UnhandledExceptionSource.AppDomain, nested));
        Assert.False(logger.LogUnhandledException(UnhandledExceptionSource.UnobservedTask, inner));
        Assert.Equal(2, sink.Records.Count);

        var nestedRecord = sink.Records[1];
        Assert.Contains("System.InvalidOperationException", nestedRecord.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("inner_count=1", nestedRecord.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("inner1_type=System.IO.IOException", nestedRecord.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("inner1_hresult=0x", nestedRecord.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("WindowsEventLogTests.ThrowAndCatch", nestedRecord.FormattedMessage, StringComparison.Ordinal);
        foreach (var canary in FakeCanaries)
        {
            Assert.DoesNotContain(canary, nestedRecord.FormattedMessage, StringComparison.OrdinalIgnoreCase);
        }

        // AggregateException with multiple inners -> logged once.
        var agg = new AggregateException(
            CombinedCanaryPayload,
            new TimeoutException(CombinedCanaryPayload),
            new SocketException());
        Assert.True(logger.LogUnhandledException(UnhandledExceptionSource.UnobservedTask, agg));
        Assert.False(logger.LogUnhandledException(UnhandledExceptionSource.AppDomain, agg));
        Assert.Equal(3, sink.Records.Count);
        Assert.Contains("inner_count=2", sink.Records[2].FormattedMessage, StringComparison.Ordinal);
    }

    [Fact]
    public async Task AppWorksNormallyWhenEventLogCannotBeWritten()
    {
        using var throwingLogger = new AppEventLogger(
            new ThrowingSink(),
            ownsSink: true,
            coalesceWindow: TimeSpan.FromMilliseconds(20),
            synchronous: false);

        using var failingLogger = new AppEventLogger(
            new AlwaysFalseSink(),
            ownsSink: true,
            coalesceWindow: TimeSpan.Zero,
            synchronous: true);

        foreach (var logger in new[] { throwingLogger, failingLogger })
        {
            logger.LogAppStarted(AppPackageMode.Store, AppLaunchMode.Normal);
            logger.LogUploadsFinished(5, 1, 0, 100);
            logger.LogOfflineDetected(OfflineOperation.Transfer);
            logger.LogActionFailed(AppAction.Upload, new HttpRequestException(CombinedCanaryPayload));
            logger.LogUnhandledException(
                UnhandledExceptionSource.UnobservedTask,
                new InvalidOperationException(CombinedCanaryPayload));
            logger.Flush(TimeSpan.FromMilliseconds(200));
            logger.LogAppStopped(50);
        }

        // Exercise TransferService wired with the throwing logger to confirm normal app operations continue.
        var completed = new TaskCompletionSource<TransferItem>();
        var service = new TransferService(
            post: action => action(),
            upload: (req, progress, ct) =>
            {
                if (req.FileName == "fail.txt")
                {
                    throw new IOException(CombinedCanaryPayload);
                }
                progress(100, 100);
                return Task.FromResult(false);
            },
            download: (_, _, _) => Task.CompletedTask,
            formatError: ErrorText.FormatError,
            isUnauthorized: _ => false,
            onError: (direction, ex) =>
            {
                throwingLogger.LogActionFailed(
                    direction == TransferDirection.Upload ? AppAction.Upload : AppAction.Download,
                    ex);
            });

        service.TransferFinished += item =>
        {
            if (item.Title == "ok.txt")
            {
                completed.TrySetResult(item);
            }
        };

        var failedItem = service.EnqueueUpload(new TransferUploadRequest("a", "fail.txt", "", null, false));
        var okItem = service.EnqueueUpload(new TransferUploadRequest("b", "ok.txt", "", null, false));

        var done = await completed.Task.WaitAsync(TimeSpan.FromSeconds(5), TestContext.Current.CancellationToken);
        Assert.Equal(TransferState.Completed, done.State);
        Assert.Equal(TransferState.Completed, okItem.State);
        // Wait briefly for the failed transfer callback to finish.
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(5);
        while (failedItem.State != TransferState.Failed && DateTime.UtcNow < deadline)
        {
            await Task.Delay(10, TestContext.Current.CancellationToken);
        }
        Assert.Equal(TransferState.Failed, failedItem.State);
    }

    [Fact]
    public void RepeatedEventsAreGroupedToPreventFlooding()
    {
        var sink = new CapturingSink();
        using var logger = new AppEventLogger(
            sink,
            ownsSink: false,
            coalesceWindow: TimeSpan.FromMinutes(1),
            synchronous: true);

        var ex = new IOException(CombinedCanaryPayload);
        for (var i = 0; i < 2000; i++)
        {
            logger.LogUploadsFinished(succeeded: 1, failed: 0, canceled: 0, durationMs: 5);
        }
        for (var i = 0; i < 500; i++)
        {
            logger.LogFileSkipped(FileSkipReason.InUse, 1);
        }
        for (var i = 0; i < 300; i++)
        {
            logger.LogOperationRetried(RetryOperation.Transfer, RetryReason.Network, 1);
        }
        for (var i = 0; i < 100; i++)
        {
            logger.LogActionFailed(AppAction.Upload, ex);
        }

        // Nothing flushed yet during the coalescing window.
        Assert.Empty(sink.Records);

        logger.Flush();

        Assert.Equal(4, sink.Records.Count);
        var uploads = Assert.Single(sink.Records, r => r.EventId == AppEventId.UploadsFinished);
        Assert.Contains("succeeded=2000 failed=0 canceled=0 duration_ms=10000", uploads.FormattedMessage, StringComparison.Ordinal);

        var skipped = Assert.Single(sink.Records, r => r.EventId == AppEventId.FileSkipped);
        Assert.Contains("reason=in_use count=500", skipped.FormattedMessage, StringComparison.Ordinal);

        var retries = Assert.Single(sink.Records, r => r.EventId == AppEventId.OperationRetried);
        Assert.Contains("operation=transfer reason=network count=300", retries.FormattedMessage, StringComparison.Ordinal);

        var failures = Assert.Single(sink.Records, r => r.EventId == AppEventId.ActionFailed);
        Assert.Contains("action=upload", failures.FormattedMessage, StringComparison.Ordinal);
        Assert.Contains("count=100", failures.FormattedMessage, StringComparison.Ordinal);
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    private static TException ThrowAndCatch<TException>(Func<TException> factory) where TException : Exception
    {
        try
        {
            throw factory();
        }
        catch (TException ex)
        {
            return ex;
        }
    }

    private sealed class CapturingSink : IWindowsEventSink
    {
        private readonly object _gate = new();
        private readonly List<WindowsEventRecord> _records = new();

        public IReadOnlyList<WindowsEventRecord> Records
        {
            get
            {
                lock (_gate)
                {
                    return _records.ToList();
                }
            }
        }

        public bool Write(WindowsEventRecord record)
        {
            lock (_gate)
            {
                _records.Add(record);
            }
            return true;
        }

        public void Dispose() { }
    }

    private sealed class ThrowingSink : IWindowsEventSink
    {
        public bool Write(WindowsEventRecord record) =>
            throw new UnauthorizedAccessException("Event Log access denied");

        public void Dispose() =>
            throw new InvalidOperationException("Dispose failed");
    }

    private sealed class AlwaysFalseSink : IWindowsEventSink
    {
        public bool Write(WindowsEventRecord record) => false;
        public void Dispose() { }
    }
}
