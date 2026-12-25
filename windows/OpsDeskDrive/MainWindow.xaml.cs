using System.Diagnostics;
using System.Text.Json;
using System.Collections.ObjectModel;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.Windows.Storage.Pickers;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using Windows.Graphics;

namespace OpsDeskDrive;

public sealed partial class MainWindow : Window
{
    private readonly DriveVaultService _vault = new();
    private readonly ObservableCollection<DriveItemViewModel> _items = new();
    private readonly AppSettings _settings;
    private readonly CancellationTokenSource _lifecycleCts = new();
    private ReleaseUpdateInfo? _pendingUpdate;
    private string? _downloadedInstallerPath;
    private bool _updateOperationRunning;
    private bool _createAccountMode;
    private bool _isBusy;

    public MainWindow(bool forceOnboardingForSmokeTest = false)
    {
        InitializeComponent();

        if (MicaController.IsSupported())
        {
            SystemBackdrop = new MicaBackdrop();
        }

        try
        {
            AppWindow.Resize(new SizeInt32(1140, 760));
        }
        catch
        {
            // Keep default window size if resizing is unavailable.
        }

        _settings = AppSettingsService.Load();
        AuthServerUrlBox.Text = _settings.ServerUrl;
        AuthEmailBox.Text = _settings.Email;
        KeepSignedInCheckBox.IsChecked = _settings.KeepSignedIn;

        FilesListView.ItemsSource = _items;
        Closed += (_, _) =>
        {
            _lifecycleCts.Cancel();
            _lifecycleCts.Dispose();
            _vault.Dispose();
        };

        ShowSignInView();

        if (!forceOnboardingForSmokeTest)
        {
            _ = InitializeSessionOnStartupAsync();
            if (_settings.AutoCheckUpdates)
            {
                _ = RunAutoUpdateLoopAsync(_lifecycleCts.Token);
            }
        }
    }

    public void VerifyUiReadyForSmokeTest()
    {
        if (SignInView is null || VaultView is null || FilesListView is null ||
            UpdateBanner is null || UpdateActionButton is null)
        {
            throw new InvalidOperationException("MainWindow XAML tree failed to initialize.");
        }

        if (SignInView.Visibility != Visibility.Visible)
        {
            throw new InvalidOperationException("Expected Sign-In view to be visible on clean launch.");
        }

        // Fails here, not on the user's first upload, if the pickers are missing from the package.
        _ = CreateUploadPicker();
        _ = CreateSavePicker("smoke-test.txt");

        // Run local update and platform-protection smoke checks.
        AutoUpdateService.RunSelfCheckForSmokeTest();
    }

    // -------------------------------------------------------------------------
    // Sign-in and session restore
    // -------------------------------------------------------------------------

    private void ShowSignInView()
    {
        SignInView.Visibility = Visibility.Visible;
        VaultView.Visibility = Visibility.Collapsed;
    }

    private void ShowVaultView(string email)
    {
        AccountText.Text = email;
        FolderLocationText.Text = GetFolderLocation();
        SyncStatusText.Text = "The icon by the clock shows whether your files are up to date.";
        SignInView.Visibility = Visibility.Collapsed;
        VaultView.Visibility = Visibility.Visible;
        SettingsPage.Visibility = Visibility.Visible;
        FilesPage.Visibility = Visibility.Collapsed;
        MainNavigation.SelectedItem = SettingsNavItem;
        UpdateActionButtons();
    }

    private void SetAuthMode(bool createAccount)
    {
        _createAccountMode = createAccount;
        AuthHeadingText.Text = createAccount
            ? "Create an account"
            : "Sign in";
        AuthSubmitButton.Content = createAccount ? "Create account" : "Sign in";
        AuthSwitchModeButton.Content = createAccount
            ? "Sign in instead"
            : "Create an account";
        AuthConfirmPasswordPanel.Visibility = createAccount ? Visibility.Visible : Visibility.Collapsed;
        AuthStatusBar.IsOpen = false;
    }

    private async Task InitializeSessionOnStartupAsync()
    {
        var saved = _settings.KeepSignedIn ? AppSettingsService.GetSavedSession(_settings) : null;
        if (saved is not null)
        {
            SetAuthBusy(true);
            try
            {
                await _vault.RestoreSessionAsync(
                    _settings.ServerUrl,
                    saved.SessionToken,
                    saved.Email,
                    saved.KekBase64);
                await LoadNodesInternalAsync();
                ShowVaultView(saved.Email);
                SetStatus(InfoBarSeverity.Success, "Signed in", $"Loaded {_items.Count} item(s).");
                await StartExplorerFolderAsync(_settings.ServerUrl, saved.SessionToken, saved.KekBase64);
                return;
            }
            catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
            {
                AppSettingsService.SetSavedSession(_settings, null);
                AppSettingsService.Save(_settings);
                SetAuthStatus(
                    InfoBarSeverity.Informational,
                    "Session expired",
                    "Enter your password to sign in again.");
            }
            catch (Exception ex)
            {
                SetAuthStatus(
                    InfoBarSeverity.Warning,
                    "Could not auto-sign in",
                    DriveVaultService.FormatError(ex));
            }
            finally
            {
                SetAuthBusy(false);
            }
            return;
        }

        // First-time experience: detect whether the server already has an account so we show
        // "Create Account" automatically on a fresh server and "Sign In" once an account exists.
        try
        {
            var status = await DriveVaultService.CheckServerAuthStatusAsync(_settings.ServerUrl);
            SetAuthMode(createAccount: !status.HasUsers);
        }
        catch
        {
            ServerPanel.Visibility = Visibility.Visible;
        }
    }

    private void OnToggleAuthModeClick(object sender, RoutedEventArgs e)
    {
        SetAuthMode(!_createAccountMode);
    }

    private void OnServerLinkClick(object sender, RoutedEventArgs e)
    {
        ServerPanel.Visibility = ServerPanel.Visibility == Visibility.Visible
            ? Visibility.Collapsed
            : Visibility.Visible;
    }

    private void OnMainNavigationChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs e)
    {
        if (sender.SelectedItem is not NavigationViewItem item)
        {
            return;
        }

        var showFiles = string.Equals(item.Tag as string, "Files", StringComparison.Ordinal);
        SettingsPage.Visibility = showFiles ? Visibility.Collapsed : Visibility.Visible;
        FilesPage.Visibility = showFiles ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnOpenFolderClick(object sender, RoutedEventArgs e)
    {
        var folder = GetFolderLocation();
        try
        {
            Directory.CreateDirectory(folder);
            Process.Start(new ProcessStartInfo(folder) { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Could not open folder", ex.Message);
        }
    }

    private static string GetFolderLocation()
    {
        var localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        var foldersFile = Path.Combine(localAppData, "OpsDeskDrive", "folders.json");
        try
        {
            using var document = JsonDocument.Parse(File.ReadAllText(foldersFile));
            foreach (var property in document.RootElement.EnumerateObject())
            {
                if (property.Value.ValueKind == JsonValueKind.String)
                {
                    var path = property.Value.GetString();
                    if (!string.IsNullOrWhiteSpace(path))
                    {
                        return path;
                    }
                }
            }
        }
        catch
        {
            // Fall back to the standard folder name.
        }

        var userProfile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        return Path.Combine(userProfile, "OpsDesk Drive");
    }

    private async void OnCheckServerClick(object sender, RoutedEventArgs e)
    {
        var url = (AuthServerUrlBox.Text ?? string.Empty).Trim();
        SetAuthBusy(true);
        try
        {
            var status = await DriveVaultService.CheckServerAuthStatusAsync(url);
            _settings.ServerUrl = url;
            AppSettingsService.Save(_settings);

            SetAuthMode(createAccount: !status.HasUsers);
            SetAuthStatus(
                InfoBarSeverity.Success,
                "Server connected",
                status.HasUsers
                    ? "Server is online. Sign in with your email and password."
                    : "Server is online and ready — create your account to get started.");
        }
        catch (Exception ex)
        {
            SetAuthStatus(InfoBarSeverity.Error, "Cannot reach server", DriveVaultService.FormatError(ex));
        }
        finally
        {
            SetAuthBusy(false);
        }
    }

    private async void OnAuthSubmitClick(object sender, RoutedEventArgs e)
    {
        var serverUrl = (AuthServerUrlBox.Text ?? string.Empty).Trim();
        var email = (AuthEmailBox.Text ?? string.Empty).Trim();
        var password = AuthPasswordBox.Password ?? string.Empty;
        var keepSignedIn = KeepSignedInCheckBox.IsChecked == true;

        if (!Uri.TryCreate(serverUrl, UriKind.Absolute, out var uri) ||
            (uri.Scheme != Uri.UriSchemeHttp && uri.Scheme != Uri.UriSchemeHttps))
        {
            ServerPanel.Visibility = Visibility.Visible;
            SetAuthStatus(InfoBarSeverity.Warning, "Invalid Server URL", "Enter a valid http:// or https:// server address.");
            return;
        }

        if (string.IsNullOrWhiteSpace(email) || !email.Contains('@'))
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Email Required", "Enter a valid email address.");
            return;
        }

        if (string.IsNullOrEmpty(password))
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Password Required", "Enter your password.");
            return;
        }

        if (_createAccountMode)
        {
            if (password.Length < 8)
            {
                SetAuthStatus(InfoBarSeverity.Warning, "Password Too Short", "Use at least 8 characters for your vault password.");
                return;
            }

            if (!string.Equals(password, AuthConfirmPasswordBox.Password, StringComparison.Ordinal))
            {
                SetAuthStatus(InfoBarSeverity.Warning, "Passwords Do Not Match", "Re-enter the same password in both fields.");
                return;
            }
        }

        SetAuthBusy(true);
        try
        {
            var signedIn = _createAccountMode
                ? await _vault.RegisterAccountAsync(serverUrl, email, password)
                : await _vault.SignInAsync(serverUrl, email, password);

            await LoadNodesInternalAsync();

            _settings.ServerUrl = serverUrl;
            _settings.Email = signedIn.Email;
            _settings.KeepSignedIn = keepSignedIn;
            AppSettingsService.SetSavedSession(
                _settings,
                keepSignedIn
                    ? new SavedSessionCredentials
                    {
                        SessionToken = signedIn.SessionToken,
                        Email = signedIn.Email,
                        KekBase64 = signedIn.KekBase64,
                    }
                    : null);
            AppSettingsService.Save(_settings);

            AuthPasswordBox.Password = string.Empty;
            AuthConfirmPasswordBox.Password = string.Empty;

            ShowVaultView(signedIn.Email);
            SetStatus(
                InfoBarSeverity.Success,
                _createAccountMode ? "Account created" : "Signed in",
                _createAccountMode
                    ? "Your account is ready."
                    : $"Loaded {_items.Count} item(s).");
            if (keepSignedIn)
            {
                await StartExplorerFolderAsync(serverUrl, signedIn.SessionToken, signedIn.KekBase64);
            }
        }
        catch (Exception ex)
        {
            SetAuthStatus(
                InfoBarSeverity.Error,
                _createAccountMode ? "Could not create account" : "Sign-in failed",
                DriveVaultService.FormatError(ex));
        }
        finally
        {
            SetAuthBusy(false);
        }
    }

    /// <summary>Show the vault in File Explorer. The app itself works without it.</summary>
    private async Task StartExplorerFolderAsync(string serverUrl, string sessionToken, string kekBase64)
    {
        try
        {
            await ExplorerService.SignInAsync(serverUrl, sessionToken, kekBase64);
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Warning, "Signed in, but not in File Explorer", ex.Message);
        }
    }

    private async void OnSignOutClick(object sender, RoutedEventArgs e)
    {
        if (_isBusy)
        {
            return;
        }

        SetBusy(true, "Signing out...");
        try
        {
            try
            {
                await ExplorerService.SignOutAsync();
            }
            catch (Exception ex)
            {
                SetStatus(InfoBarSeverity.Error, "Could not sign out", ex.Message);
                return;
            }
            await _vault.SignOutAsync();
            AppSettingsService.SetSavedSession(_settings, null);
            AppSettingsService.Save(_settings);
            _items.Clear();
            SetAuthMode(createAccount: false);
            ShowSignInView();
            SetAuthStatus(InfoBarSeverity.Informational, "Signed out", "Your session was revoked and keys were cleared from memory.");
        }
        finally
        {
            SetBusy(false, null);
        }
    }

    private void SetAuthBusy(bool busy)
    {
        AuthBusyRing.IsActive = busy;
        AuthBusyRing.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
        AuthSubmitButton.IsEnabled = !busy;
        AuthSwitchModeButton.IsEnabled = !busy;
        AuthCheckServerButton.IsEnabled = !busy;
    }

    private void SetAuthStatus(InfoBarSeverity severity, string title, string message)
    {
        AuthStatusBar.Severity = severity;
        AuthStatusBar.Title = title;
        AuthStatusBar.Message = message;
        AuthStatusBar.IsOpen = true;
    }

    // -------------------------------------------------------------------------
    // Main Vault Actions
    // -------------------------------------------------------------------------

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected)
        {
            return;
        }

        await RunBusyAsync("Refreshing file list...", async () =>
        {
            await LoadNodesInternalAsync();
            SetStatus(InfoBarSeverity.Success, "Refreshed", $"Loaded {_items.Count} item(s).");
        });
    }

    // Microsoft.Windows.Storage.Pickers, because the older Windows.Storage.Pickers crash the app when
    // it runs as administrator.
    private FileOpenPicker CreateUploadPicker()
    {
        var picker = new FileOpenPicker(AppWindow.Id);
        picker.FileTypeFilter.Add("*");
        return picker;
    }

    private FileSavePicker CreateSavePicker(string fileName)
    {
        var picker = new FileSavePicker(AppWindow.Id) { SuggestedFileName = fileName };
        var ext = Path.GetExtension(fileName);
        if (!string.IsNullOrEmpty(ext))
        {
            picker.FileTypeChoices.Add(
                $"{ext.TrimStart('.').ToUpperInvariant()} File",
                new List<string> { ext });
        }
        else
        {
            picker.FileTypeChoices.Add("Binary File", new List<string> { ".bin" });
        }
        return picker;
    }

    /// <summary>Returns the chosen path, or null if the user cancelled or the picker failed.</summary>
    private async Task<string?> PickPathAsync(Func<Task<string?>> pick)
    {
        try
        {
            return await pick();
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Could not open the file picker", ex.Message);
            return null;
        }
    }

    private async void OnUploadClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected)
        {
            return;
        }

        var path = await PickPathAsync(async () => (await CreateUploadPicker().PickSingleFileAsync())?.Path);
        if (path is null)
        {
            return;
        }

        var fileName = Path.GetFileName(path);
        var resume = ResumeToggle.IsOn;
        await RunBusyAsync($"Encrypting and uploading '{fileName}'...", async () =>
        {
            var res = await _vault.UploadFileAsync(
                path,
                fileName,
                mimeType: string.Empty,
                parentId: null,
                resume: resume);

            SetStatus(
                InfoBarSeverity.Success,
                $"Uploaded {fileName}",
                $"{res.SizeBytes / 1024} KB ready.");

            await LoadNodesInternalAsync();
        });
    }

    private async void OnDownloadClick(object sender, RoutedEventArgs e)
    {
        if (FilesListView.SelectedItem is not DriveItemViewModel selected || selected.IsDir)
        {
            return;
        }

        var destPath = await PickPathAsync(async () => (await CreateSavePicker(selected.Name).PickSaveFileAsync())?.Path);
        if (destPath is null)
        {
            return;
        }

        await RunBusyAsync($"Downloading and verifying '{selected.Name}'...", async () =>
        {
            await _vault.DownloadFileAsync(selected.NodeId, destPath);
            SetStatus(
                InfoBarSeverity.Success,
                $"Downloaded {selected.Name}",
                $"Saved to {destPath}");
        });
    }

    private async void OnDeleteClick(object sender, RoutedEventArgs e)
    {
        if (FilesListView.SelectedItem is not DriveItemViewModel selected)
        {
            return;
        }

        var confirm = new ContentDialog
        {
            Title = "Delete Item",
            Content = $"Delete '{selected.Path}'? It will be marked deleted and reclaimed after the server's GC grace period.",
            PrimaryButtonText = "Delete",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = Content.XamlRoot,
        };

        if (await confirm.ShowAsync() != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync($"Deleting '{selected.Name}'...", async () =>
        {
            await _vault.DeleteNodeAsync(selected.NodeId);
            SetStatus(InfoBarSeverity.Success, "Deleted", $"Deleted {selected.Path}");
            await LoadNodesInternalAsync();
        });
    }

    private async void OnChangesClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected)
        {
            return;
        }

        IReadOnlyList<SyncEventViewModel>? events = null;
        await RunBusyAsync("Fetching recent changes...", async () =>
        {
            events = await _vault.ListChangesAsync(sinceSeq: 0, limit: 100);
        });

        if (events is null)
        {
            return;
        }

        var logBody = events.Count == 0
            ? "No sync events recorded yet."
            : string.Join(Environment.NewLine, events.Select(ev => ev.SummaryLine));

        var dialog = new ContentDialog
        {
            Title = $"Recent changes ({events.Count})",
            Content = new ScrollViewer
            {
                MaxHeight = 400,
                Content = new TextBlock
                {
                    Text = logBody,
                    FontFamily = new FontFamily("Consolas"),
                    IsTextSelectionEnabled = true,
                },
            },
            CloseButtonText = "Close",
            XamlRoot = Content.XamlRoot,
        };
        await dialog.ShowAsync();
    }

    private void OnFileSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        UpdateActionButtons();
    }

    private async Task LoadNodesInternalAsync()
    {
        var nodes = await _vault.ListNodesAsync();
        _items.Clear();
        foreach (var node in nodes)
        {
            _items.Add(node);
        }
        EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        EmptyStateText.Text = _items.Count == 0
            ? "Your vault is empty. Click Upload File... to encrypt and upload your first file."
            : string.Empty;
        UpdateActionButtons();
    }

    private async Task RunBusyAsync(string statusMessage, Func<Task> action)
    {
        if (_isBusy)
        {
            return;
        }

        SetBusy(true, statusMessage);
        try
        {
            await action();
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            AppSettingsService.SetSavedSession(_settings, null);
            AppSettingsService.Save(_settings);
            ShowSignInView();
            SetAuthStatus(InfoBarSeverity.Warning, "Session expired", "Sign in again with your email and password.");
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Operation failed", DriveVaultService.FormatError(ex));
        }
        finally
        {
            SetBusy(false, null);
        }
    }

    private void SetBusy(bool busy, string? message)
    {
        _isBusy = busy;
        BusyRing.IsActive = busy;
        BusyRing.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
        RefreshButton.IsEnabled = !busy;
        SignOutButton.IsEnabled = !busy;
        if (busy && message is not null)
        {
            SetStatus(InfoBarSeverity.Informational, "Working...", message);
        }
        UpdateActionButtons();
    }

    private void UpdateActionButtons()
    {
        var ready = !_isBusy && _vault.IsConnected;
        var selected = FilesListView.SelectedItem as DriveItemViewModel;
        UploadButton.IsEnabled = ready;
        ChangesButton.IsEnabled = ready;
        DownloadButton.IsEnabled = ready && selected is { IsDir: false };
        DeleteButton.IsEnabled = ready && selected is not null;
    }

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Title = title;
        StatusBar.Message = message;
    }

    // -------------------------------------------------------------------------
    // Automatic Release Updates
    // -------------------------------------------------------------------------

    private async Task RunAutoUpdateLoopAsync(CancellationToken ct)
    {
        try
        {
            await Task.Delay(TimeSpan.FromSeconds(3), ct);
            await CheckForUpdatesInternalAsync(interactive: false, ct);

            using var timer = new PeriodicTimer(TimeSpan.FromHours(6));
            while (await timer.WaitForNextTickAsync(ct))
            {
                if (_settings.AutoCheckUpdates)
                {
                    await CheckForUpdatesInternalAsync(interactive: false, ct);
                }
            }
        }
        catch (OperationCanceledException)
        {
            // Window closed.
        }
    }

    private async Task CheckForUpdatesInternalAsync(bool interactive, CancellationToken ct)
    {
        if (_updateOperationRunning)
        {
            return;
        }

        _updateOperationRunning = true;
        try
        {
            var token = AppSettingsService.GetGitHubToken(_settings);
            var result = await AutoUpdateService.CheckForUpdateAsync(_settings.GitHubRepo, token, ct);

            switch (result.Status)
            {
                case UpdateCheckStatus.UpdateAvailable when result.Release is not null:
                    _pendingUpdate = result.Release;
                    _downloadedInstallerPath = null;
                    ShowUpdateBanner(
                        InfoBarSeverity.Informational,
                        $"Update available: OpsDesk Drive {result.Release.TagName}",
                        $"Current version: {AutoUpdateService.GetCurrentVersionString()}. This update is ready.",
                        "Install & Restart",
                        buttonEnabled: true);

                    if (_settings.AutoDownloadUpdates)
                    {
                        await DownloadPendingUpdateAsync(token, ct);
                    }
                    break;

                case UpdateCheckStatus.UpToDate:
                    if (interactive)
                    {
                        SetStatus(InfoBarSeverity.Success, "Up to date", result.Message);
                    }
                    break;

                case UpdateCheckStatus.AuthRequired:
                    if (interactive)
                    {
                        SetStatus(InfoBarSeverity.Warning, "GitHub token needed for private repo", result.Message);
                    }
                    break;

                default:
                    if (interactive)
                    {
                        SetStatus(InfoBarSeverity.Warning, "Update check failed", result.Message);
                    }
                    break;
            }
        }
        catch (OperationCanceledException)
        {
            // Cancelled on close.
        }
        catch (Exception ex)
        {
            if (interactive)
            {
                SetStatus(InfoBarSeverity.Error, "Update check failed", ex.Message);
            }
        }
        finally
        {
            _updateOperationRunning = false;
        }
    }

    private async Task DownloadPendingUpdateAsync(string? token, CancellationToken ct)
    {
        var release = _pendingUpdate;
        if (release is null)
        {
            return;
        }

        try
        {
            ShowUpdateBanner(
                InfoBarSeverity.Informational,
                $"Downloading OpsDesk Drive {release.TagName}...",
                "Downloading the installer in the background.",
                "Downloading...",
                buttonEnabled: false);

            var progress = new Progress<double>(p =>
            {
                var pct = (int)Math.Round(p * 100.0);
                UpdateBanner.Message = $"Downloading {release.AssetName} ({pct}%).";
            });

            var path = await AutoUpdateService.DownloadAndVerifyInstallerAsync(release, token, progress, ct);
            _downloadedInstallerPath = path;

            ShowUpdateBanner(
                InfoBarSeverity.Success,
                $"OpsDesk Drive {release.TagName} is ready to install",
                "The update is ready. Restart to install.",
                "Restart & Update",
                buttonEnabled: true);
        }
        catch (OperationCanceledException)
        {
            // Cancelled on close.
        }
        catch (Exception ex)
        {
            ShowUpdateBanner(
                InfoBarSeverity.Error,
                $"Could not download {release.TagName}",
                ex.Message,
                "Retry Update",
                buttonEnabled: true);
        }
    }

    private async void OnInstallUpdateClick(object sender, RoutedEventArgs e)
    {
        if (_pendingUpdate is null)
        {
            return;
        }

        if (_isBusy)
        {
            UpdateBanner.Severity = InfoBarSeverity.Warning;
            UpdateBanner.Message = "Wait for the current upload or download to finish before restarting to update.";
            return;
        }

        if (_updateOperationRunning)
        {
            return;
        }

        _updateOperationRunning = true;
        try
        {
            if (string.IsNullOrWhiteSpace(_downloadedInstallerPath) || !File.Exists(_downloadedInstallerPath))
            {
                var token = AppSettingsService.GetGitHubToken(_settings);
                await DownloadPendingUpdateAsync(token, _lifecycleCts.Token);
            }

            if (string.IsNullOrWhiteSpace(_downloadedInstallerPath) || !File.Exists(_downloadedInstallerPath))
            {
                return;
            }

            AutoUpdateService.LaunchSilentInstaller(_downloadedInstallerPath);
            Application.Current.Exit();
        }
        catch (Exception ex)
        {
            ShowUpdateBanner(
                InfoBarSeverity.Error,
                "Update installation failed",
                ex.Message,
                "Retry Update",
                buttonEnabled: true);
        }
        finally
        {
            _updateOperationRunning = false;
        }
    }

    private async void OnOpenUpdateSettingsClick(object sender, RoutedEventArgs e)
    {
        var autoCheckToggle = new ToggleSwitch
        {
            Header = "Check for updates automatically",
            OnContent = "On (startup & every 6 hours)",
            OffContent = "Off",
            IsOn = _settings.AutoCheckUpdates,
        };

        var autoDownloadToggle = new ToggleSwitch
        {
            Header = "Download updates in the background",
            OnContent = "On",
            OffContent = "Off",
            IsOn = _settings.AutoDownloadUpdates,
        };

        var repoBox = new TextBox
        {
            Header = "GitHub Repository",
            Text = _settings.GitHubRepo,
            PlaceholderText = "owner/repo",
        };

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

        var clearTokenCheck = new CheckBox
        {
            Content = "Clear saved GitHub token",
            Visibility = hasSavedToken ? Visibility.Visible : Visibility.Collapsed,
        };

        var versionNote = new TextBlock
        {
            Text = $"Installed version: {AutoUpdateService.GetCurrentVersionString()}. Updates are verified before they run.",
            TextWrapping = TextWrapping.Wrap,
            FontSize = 12,
        };

        var panel = new StackPanel { Spacing = 12, MinWidth = 420 };
        panel.Children.Add(versionNote);
        panel.Children.Add(autoCheckToggle);
        panel.Children.Add(autoDownloadToggle);
        panel.Children.Add(repoBox);
        panel.Children.Add(tokenBox);
        panel.Children.Add(clearTokenCheck);

        var dialog = new ContentDialog
        {
            Title = "App Updates",
            Content = panel,
            PrimaryButtonText = "Save & Check Now",
            SecondaryButtonText = "Save",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };

        var choice = await dialog.ShowAsync();
        if (choice == ContentDialogResult.None)
        {
            return;
        }

        _settings.AutoCheckUpdates = autoCheckToggle.IsOn;
        _settings.AutoDownloadUpdates = autoDownloadToggle.IsOn;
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

        if (choice == ContentDialogResult.Primary)
        {
            await CheckForUpdatesInternalAsync(interactive: true, _lifecycleCts.Token);
        }
    }

    private void ShowUpdateBanner(
        InfoBarSeverity severity,
        string title,
        string message,
        string actionLabel,
        bool buttonEnabled)
    {
        UpdateBanner.Severity = severity;
        UpdateBanner.Title = title;
        UpdateBanner.Message = message;
        UpdateActionButton.Content = actionLabel;
        UpdateActionButton.IsEnabled = buttonEnabled;
        UpdateBanner.IsOpen = true;
    }
}
