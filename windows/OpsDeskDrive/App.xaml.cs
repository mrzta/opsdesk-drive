using System.Runtime.InteropServices;
using Microsoft.UI.Xaml;
using OpsDeskDrive.Services;

namespace OpsDeskDrive;

public partial class App : Application
{
    private MainWindow? _window;
    private readonly bool _smokeTest;
    private readonly bool _backgroundUpdate;
    private readonly string? _smokeTestOut;
    private readonly string? _sample;
    private readonly ActivationRequest _activation;

    public App()
    {
        var args = Environment.GetCommandLineArgs();
        _activation = ActivationRequest.Parse(args.Skip(1));
        _smokeTest = args.Any(a => string.Equals(a, "--smoke-test", StringComparison.OrdinalIgnoreCase));
        // Started now and then by the tray program, which has no update code of its own.
        _backgroundUpdate = args.Contains("--background-update", StringComparer.OrdinalIgnoreCase);
        _smokeTestOut = args
            .FirstOrDefault(a => a.StartsWith("--smoke-test-out=", StringComparison.OrdinalIgnoreCase))
            ?.Substring("--smoke-test-out=".Length);

        _sample = args.FirstOrDefault(a => a.StartsWith("--sample=", StringComparison.Ordinal))?["--sample=".Length..];
        if (_sample is not null && args.FirstOrDefault(a => a.StartsWith("--sample-theme=", StringComparison.Ordinal)) is { } theme)
        {
            // For pictures of both, whatever this PC is set to.
            RequestedTheme = theme.EndsWith("=dark", StringComparison.Ordinal) ? ApplicationTheme.Dark : ApplicationTheme.Light;
        }

        UnhandledException += OnAppUnhandledException;
        AppDomain.CurrentDomain.UnhandledException += OnDomainUnhandledException;
        TaskScheduler.UnobservedTaskException += OnUnobservedTaskException;

        try
        {
            InitializeComponent();
        }
        catch (Exception ex)
        {
            ReportFatalError("Failed to initialize XAML resources.", ex);
            throw;
        }
    }

    protected override async void OnLaunched(LaunchActivatedEventArgs args)
    {
        if (_backgroundUpdate)
        {
            if (PackageService.IsStoreVersion)
            {
                Environment.Exit(0);
                return;
            }
            AppEventLog.Current.LogAppStarted(
                AppPackageMode.Standalone,
                AppLaunchMode.BackgroundUpdate);
            try
            {
                await AutoUpdateService.UpdateInBackgroundAsync();
            }
            catch (Exception ex)
            {
                AppEventLog.LogActionErrorOrOffline(AppAction.Update, OfflineOperation.UpdateCheck, ex);
                LogCrash("Background update failed", ex);
            }
            AppEventLog.Shutdown();
            Environment.Exit(0);
            return;
        }

        // The check of a build and the sample pages have nothing to do with an app that is open.
        if (!_smokeTest && _sample is null && !SingleInstanceService.Acquire())
        {
            if (_activation.Action != ActivationAction.None)
            {
                SingleInstanceService.SendToFirstInstance(_activation);
            }
            SingleInstanceService.BringFirstInstanceToFront();
            // Without a window nothing else would end this one.
            Environment.Exit(0);
            return;
        }

        var launchMode = _smokeTest ? AppLaunchMode.SmokeTest
            : _sample is not null ? AppLaunchMode.Sample
            : AppLaunchMode.Normal;
        AppEventLog.Current.LogAppStarted(
            PackageService.IsStoreVersion ? AppPackageMode.Store : AppPackageMode.Standalone,
            launchMode);

        try
        {
            _window = new MainWindow(forceOnboardingForSmokeTest: _smokeTest || _sample is not null);
            _window.Activate();
            var window = _window!;
            SingleInstanceService.ListenForActivation(request =>
                window.DispatcherQueue.TryEnqueue(() =>
                {
                    window.Activate();
                    window.HandleActivation(request);
                }));
            if (_activation.Action != ActivationAction.None)
            {
                window.HandleActivation(_activation);
            }
            if (_sample is not null)
            {
                _window.ShowSample(_sample);
            }

            if (_smokeTest)
            {
                RunSmokeTest(_window);
            }
        }
        catch (Exception ex)
        {
            ReportFatalError("Failed to launch OpsDesk Drive window.", ex);
            if (_smokeTest)
            {
                WriteSmokeResult($"SMOKE_TEST_FAIL: {ex}");
                Environment.Exit(1);
            }
            throw;
        }
    }

    private void RunSmokeTest(MainWindow window)
    {
        window.DispatcherQueue.TryEnqueue(() =>
        {
            try
            {
                window.VerifyUiReadyForSmokeTest();
                var suite = DriveVaultService.ProbeNativeLibrary();
                if (!suite.Contains("ML-KEM-1024", StringComparison.Ordinal))
                {
                    throw new InvalidOperationException($"Unexpected cipher suite: {suite}");
                }

                WriteSmokeResult($"SMOKE_TEST_OK: {suite}");
                AppEventLog.Shutdown();
                Environment.Exit(0);
            }
            catch (Exception ex)
            {
                LogCrash("Smoke test failed", ex);
                WriteSmokeResult($"SMOKE_TEST_FAIL: {ex}");
                Environment.Exit(1);
            }
        });
    }

    private void WriteSmokeResult(string text)
    {
        try
        {
            var path = string.IsNullOrWhiteSpace(_smokeTestOut)
                ? Path.Combine(Path.GetTempPath(), "opsdesk-smoke.txt")
                : _smokeTestOut;
            var dir = Path.GetDirectoryName(path);
            if (!string.IsNullOrEmpty(dir))
            {
                Directory.CreateDirectory(dir);
            }
            File.WriteAllText(path, text);
        }
        catch
        {
            // Best-effort diagnostic output.
        }
    }

    private void OnAppUnhandledException(object sender, Microsoft.UI.Xaml.UnhandledExceptionEventArgs e)
    {
        AppEventLog.Current.LogUnhandledException(UnhandledExceptionSource.WinUiThread, e.Exception);
        LogCrash("WinUI UnhandledException", e.Exception);
        if (_smokeTest)
        {
            WriteSmokeResult($"SMOKE_TEST_FAIL: {e.Exception}");
            Environment.Exit(1);
            return;
        }

        ShowErrorDialog("OpsDesk Drive encountered an unexpected error", e.Exception);
    }

    private void OnDomainUnhandledException(object sender, System.UnhandledExceptionEventArgs e)
    {
        var eventEx = e.ExceptionObject as Exception ?? new InvalidOperationException();
        AppEventLog.Current.LogUnhandledException(UnhandledExceptionSource.AppDomain, eventEx);
        var ex = e.ExceptionObject as Exception ?? new Exception(e.ExceptionObject?.ToString() ?? "Unknown fatal error");
        LogCrash("AppDomain UnhandledException", ex);
        if (_smokeTest)
        {
            WriteSmokeResult($"SMOKE_TEST_FAIL: {ex}");
            return;
        }

        ShowErrorDialog("OpsDesk Drive failed to start", ex);
    }

    private static void OnUnobservedTaskException(object? sender, UnobservedTaskExceptionEventArgs e)
    {
        AppEventLog.Current.LogUnhandledException(UnhandledExceptionSource.UnobservedTask, e.Exception);
        LogCrash("UnobservedTaskException", e.Exception);
        e.SetObserved();
    }

    private void ReportFatalError(string context, Exception ex)
    {
        AppEventLog.Current.LogUnhandledException(UnhandledExceptionSource.Startup, ex);
        LogCrash(context, ex);
        if (!_smokeTest)
        {
            ShowErrorDialog(context, ex);
        }
    }

    private static string LogCrash(string context, Exception ex)
    {
        var logPath = Path.Combine(AppSettingsService.AppDataDir, "crash.log");
        try
        {
            Directory.CreateDirectory(AppSettingsService.AppDataDir);
            var entry = $"[{DateTimeOffset.UtcNow:O}] {context}{Environment.NewLine}{ex}{Environment.NewLine}{Environment.NewLine}";
            File.AppendAllText(logPath, entry);
        }
        catch
        {
            // Ignore logging failures.
        }
        return logPath;
    }

    private static void ShowErrorDialog(string title, Exception ex)
    {
        try
        {
            var logPath = Path.Combine(PackageService.DataDir, "crash.log");
            var msg = $"{ErrorText.FormatError(ex)}\n\nDetails were written to:\n{logPath}";
            _ = MessageBoxW(IntPtr.Zero, msg, title, 0x00000010); // MB_ICONERROR
        }
        catch
        {
            // Ignore dialog errors.
        }
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int MessageBoxW(IntPtr hWnd, string text, string caption, uint type);
}
