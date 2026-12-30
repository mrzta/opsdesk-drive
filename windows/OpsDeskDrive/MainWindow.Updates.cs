using System.Diagnostics;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;

namespace OpsDeskDrive;

/// <summary>
/// Updates arrive by themselves. The Settings page always says how things stand, and a button in
/// the title bar appears once a restart is all that is left.
/// </summary>
public sealed partial class MainWindow
{
    private enum UpdateState { Idle, Checking, UpToDate, Available, Downloading, Ready, Failed }

    private ReleaseUpdateInfo? _pendingUpdate;
    private string? _downloadedInstallerPath;
    private string _downloadedInstallerSha256 = string.Empty;
    private bool _updateOperationRunning;
    private DateTime? _lastUpdateCheck;

    private void ShowUpdateState(UpdateState state, string? problem = null)
    {
        var installed = $"Installed version: {AutoUpdateService.GetCurrentVersionString()}";
        var next = _pendingUpdate?.TagName ?? "The update";
        UpdateHeadline.Text = state switch
        {
            UpdateState.Checking => "Checking for updates",
            UpdateState.UpToDate => "You have the latest version",
            UpdateState.Available => $"{next} is available",
            UpdateState.Downloading => $"Downloading {next}",
            UpdateState.Ready => $"{next} is ready",
            UpdateState.Failed => "Could not update",
            _ => "OpsDesk Drive",
        };
        UpdateDetail.Text = state switch
        {
            UpdateState.Failed => problem ?? installed,
            UpdateState.Ready => "It installs by itself when you are not using this window, or now if you restart.",
            UpdateState.UpToDate => $"{installed}. Last checked at {_lastUpdateCheck:t}.",
            _ => installed,
        };
        UpdateIcon.Glyph = state switch
        {
            UpdateState.UpToDate => "\uE73E",
            UpdateState.Failed => "\uE783",
            UpdateState.Available or UpdateState.Downloading => "\uE896",
            _ => "\uE895",
        };
        UpdateButton.Content = state switch
        {
            UpdateState.Available => "Install",
            UpdateState.Ready => "Restart to update",
            UpdateState.Failed => "Try again",
            _ => "Check for updates",
        };
        UpdateButton.IsEnabled = state is not (UpdateState.Checking or UpdateState.Downloading);
        UpdateProgress.Visibility = VisibleIf(state is UpdateState.Checking or UpdateState.Downloading);
        UpdateProgress.IsIndeterminate = state == UpdateState.Checking;
        UpdateProgress.Value = 0;
        RestartToUpdateButton.Visibility = VisibleIf(state == UpdateState.Ready);
    }

    private async Task RunAutoUpdateLoopAsync(CancellationToken ct)
    {
        try
        {
            await Task.Delay(TimeSpan.FromSeconds(3), ct);
            await CheckForUpdatesAsync(interactive: false, ct);

            var lastCheck = DateTimeOffset.UtcNow;
            using var timer = new PeriodicTimer(TimeSpan.FromSeconds(30));
            while (await timer.WaitForNextTickAsync(ct))
            {
                if (UpdateIsReady && WindowIsIdle())
                {
                    RestartToUpdate();
                }
                else if (!UpdateIsReady && _settings.AutoCheckUpdates &&
                    DateTimeOffset.UtcNow - lastCheck > TimeSpan.FromHours(4))
                {
                    lastCheck = DateTimeOffset.UtcNow;
                    await CheckForUpdatesAsync(interactive: false, ct);
                }
            }
        }
        catch (OperationCanceledException)
        {
            // Window closed.
        }
    }

    private bool UpdateIsReady =>
        _settings.AutoDownloadUpdates && !_updateOperationRunning && File.Exists(_downloadedInstallerPath);

    /// <summary>Nobody is using the window, and restarting it loses nothing.</summary>
    private bool WindowIsIdle() =>
        !_windowIsActive &&
        !_isBusy &&
        !TransfersPanelControl.IsBusy &&
        !AuthBusyRing.IsActive &&
        AuthPasswordBox.Password.Length == 0 &&
        VisualTreeHelper.GetOpenPopupsForXamlRoot(Content.XamlRoot).Count == 0;

    private void InstallDownloadedUpdateOnClose()
    {
        if (!UpdateIsReady)
        {
            return;
        }

        try
        {
            AutoUpdateService.LaunchSilentInstaller(
                _downloadedInstallerPath!, _downloadedInstallerSha256, openAppAfterwards: false);
        }
        catch
        {
            // The tray program tries again later.
        }
    }

    private void RestartToUpdate()
    {
        var installer = _downloadedInstallerPath;
        // Not tried again by itself if it fails; the button stays for that.
        _downloadedInstallerPath = null;
        try
        {
            AutoUpdateService.LaunchSilentInstaller(installer!, _downloadedInstallerSha256);
            Application.Current.Exit();
        }
        catch (Exception ex)
        {
            AppEventLog.Current.LogActionFailed(AppAction.Update, ex);
            ShowUpdateState(UpdateState.Failed, ErrorText.FormatError(ex));
        }
    }

    private async Task CheckForUpdatesAsync(bool interactive, CancellationToken ct)
    {
        if (_updateOperationRunning)
        {
            return;
        }

        _updateOperationRunning = true;
        try
        {
            ShowUpdateState(UpdateState.Checking);
            var token = AppSettingsService.GetGitHubToken(_settings);
            var result = await AutoUpdateService.CheckForUpdateAsync(_settings.GitHubRepo, token, ct);
            _lastUpdateCheck = DateTime.Now;

            if (result.Status == UpdateCheckStatus.UpdateAvailable && result.Release is not null)
            {
                _pendingUpdate = result.Release;
                _downloadedInstallerPath = null;
                ShowUpdateState(UpdateState.Available);
                if (_settings.AutoDownloadUpdates)
                {
                    await DownloadUpdateAsync(ct);
                }
            }
            else if (result.Status == UpdateCheckStatus.UpToDate)
            {
                ShowUpdateState(UpdateState.UpToDate);
            }
            else
            {
                // Being offline at start is nothing to report.
                ShowUpdateState(interactive ? UpdateState.Failed : UpdateState.Idle, result.Message);
            }
        }
        catch (OperationCanceledException)
        {
            // Cancelled on close.
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.Update, OfflineOperation.UpdateCheck, ex);
            ShowUpdateState(interactive ? UpdateState.Failed : UpdateState.Idle, ErrorText.FormatError(ex));
        }
        finally
        {
            _updateOperationRunning = false;
        }
    }

    private async Task DownloadUpdateAsync(CancellationToken ct)
    {
        if (_pendingUpdate is not { } update)
        {
            return;
        }
        ShowUpdateState(UpdateState.Downloading);
        var token = AppSettingsService.GetGitHubToken(_settings);
        var progress = new Progress<double>(done =>
        {
            UpdateProgress.Value = done * 100;
            if (_downloadedInstallerPath is null)
            {
                UpdateDetail.Text = $"{done:P0} of {PresentationFormat.FormatBytes((ulong)update.AssetSizeBytes)}";
            }
        });
        try
        {
            // Away from the window, which would have to stop for each small part.
            _downloadedInstallerPath = await Task.Run(
                () => AutoUpdateService.DownloadAndVerifyInstallerAsync(update, token, progress, ct), ct);
            _downloadedInstallerSha256 = update.ExpectedSha256;
            ShowUpdateState(UpdateState.Ready);
        }
        catch (Exception ex) when (ex is not OperationCanceledException)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.Update, OfflineOperation.UpdateCheck, ex);
            ShowUpdateState(UpdateState.Failed, ErrorText.FormatError(ex));
        }
    }

    private void OnRestartToUpdateClick(object sender, RoutedEventArgs e)
    {
        if (_isBusy)
        {
            SetStatus(InfoBarSeverity.Warning, "One moment", "Restart once the current upload or download is finished.");
        }
        else if (File.Exists(_downloadedInstallerPath))
        {
            RestartToUpdate();
        }
        else
        {
            _ = CheckForUpdatesAsync(interactive: true, _lifecycleCts.Token);
        }
    }

    private async void OnUpdateButtonClick(object sender, RoutedEventArgs e)
    {
        if (File.Exists(_downloadedInstallerPath))
        {
            OnRestartToUpdateClick(sender, e);
        }
        else if (_pendingUpdate is null || _settings.AutoDownloadUpdates)
        {
            await CheckForUpdatesAsync(interactive: true, _lifecycleCts.Token);
        }
        else if (!_updateOperationRunning)
        {
            _updateOperationRunning = true;
            try
            {
                await DownloadUpdateAsync(_lifecycleCts.Token);
            }
            catch (OperationCanceledException)
            {
                // Cancelled on close.
            }
            finally
            {
                _updateOperationRunning = false;
            }
            if (File.Exists(_downloadedInstallerPath))
            {
                OnRestartToUpdateClick(sender, e);
            }
        }
    }

    private void OnAutoUpdateToggled(object sender, RoutedEventArgs e)
    {
        // Also raised while the window is being built.
        if (_settings is null || _settings.AutoDownloadUpdates == AutoUpdateToggle.IsOn)
        {
            return;
        }
        _settings.AutoDownloadUpdates = AutoUpdateToggle.IsOn;
        _settings.AutoCheckUpdates = true;
        AppSettingsService.Save(_settings);
        AppEventLog.Current.LogSettingChanged(SettingKey.AutoDownloadUpdates);
    }

    private void ShowUpdatedBannerOnce()
    {
        var version = AutoUpdateService.GetCurrentVersionString();
        if (_settings.LastRunVersion == version)
        {
            return;
        }
        // Versions before v0.1.14 did not write it down, but they did leave an email behind.
        var previousRecorded = _settings.LastRunVersion is not null;
        var updated = previousRecorded || _settings.Email.Length > 0;
        _settings.LastRunVersion = version;
        AppSettingsService.Save(_settings);
        if (updated)
        {
            AppEventLog.Current.LogUpdateInstalled(UpdateInstallStage.DetectedOnStart, previousRecorded);
            UpdatedBanner.Title = $"OpsDesk Drive was updated to {version}";
            UpdatedBanner.IsOpen = true;
        }
    }

    private async void OnWhatsNewClick(object sender, RoutedEventArgs e)
    {
        UpdatedBanner.IsOpen = false;
        var tag = _pendingUpdate?.TagName ?? AutoUpdateService.GetCurrentVersionString();
        string changes;
        try
        {
            changes = await AutoUpdateService.GetWhatsNewAsync(
                _settings.GitHubRepo, AppSettingsService.GetGitHubToken(_settings), tag, _lifecycleCts.Token);
        }
        catch (OperationCanceledException)
        {
            return;
        }
        catch
        {
            changes = string.Empty;
        }

        var dialog = new ContentDialog
        {
            Title = $"What's new in {tag}",
            Content = new ScrollViewer
            {
                MaxHeight = 400,
                Content = new TextBlock
                {
                    Text = changes.Length > 0 ? changes : "The list of changes could not be loaded.",
                    TextWrapping = TextWrapping.Wrap,
                },
            },
            PrimaryButtonText = "All releases",
            CloseButtonText = "Close",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = Content.XamlRoot,
        };
        if (await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary &&
            AutoUpdateService.IsValidRepo(_settings.GitHubRepo))
        {
            Process.Start(new ProcessStartInfo($"https://github.com/{_settings.GitHubRepo}/releases") { UseShellExecute = true })?.Dispose();
        }
    }

    private async void OnOpenUpdateSettingsClick(object sender, RoutedEventArgs e)
    {
        var repoBox = new TextBox
        {
            Header = "GitHub Repository",
            Text = _settings.GitHubRepo,
            PlaceholderText = "owner/repo",
        };
        AutomationProperties.SetName(repoBox, "GitHub repository");

        var hasSavedToken = !string.IsNullOrWhiteSpace(_settings.EncryptedGitHubTokenBase64);
        var tokenBox = new PasswordBox
        {
            Header = hasSavedToken
                ? "GitHub access token (saved securely)"
                : "GitHub access token (for private repositories)",
            PlaceholderText = hasSavedToken
                ? "Leave blank to keep saved token, or paste a new token"
                : "Fine-grained PAT with Contents: Read-only",
        };
        AutomationProperties.SetName(tokenBox, "GitHub access token");

        var clearTokenCheck = new CheckBox
        {
            Content = "Clear saved GitHub token",
            Visibility = hasSavedToken ? Visibility.Visible : Visibility.Collapsed,
        };
        AutomationProperties.SetName(clearTokenCheck, "Clear saved GitHub token");

        var panel = new StackPanel { Spacing = 12, MinWidth = 420 };
        panel.Children.Add(repoBox);
        panel.Children.Add(tokenBox);
        panel.Children.Add(clearTokenCheck);

        var dialog = new ContentDialog
        {
            Title = "Where updates come from",
            Content = panel,
            PrimaryButtonText = "Save and check",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };

        var choice = await DialogForm.ShowAsync(dialog);
        if (choice == ContentDialogResult.None)
        {
            return;
        }

        if (!string.IsNullOrWhiteSpace(repoBox.Text))
        {
            _settings.GitHubRepo = repoBox.Text.Trim();
        }

        if (clearTokenCheck.IsChecked == true)
        {
            AppSettingsService.SetGitHubToken(_settings, null);
        }
        else if (!string.IsNullOrWhiteSpace(tokenBox.Password))
        {
            AppSettingsService.SetGitHubToken(_settings, tokenBox.Password);
        }

        AppSettingsService.Save(_settings);
        AppEventLog.Current.LogSettingChanged(SettingKey.UpdateSource);

        await CheckForUpdatesAsync(interactive: true, _lifecycleCts.Token);
    }
}
