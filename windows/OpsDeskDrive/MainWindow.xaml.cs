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
using OpsDeskDrive.Views;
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
    private bool _windowIsActive;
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
        TrashPageControl.Initialize(_vault);
        SharedLinksPage.Vault = _vault;
        Activated += (_, e) => _windowIsActive = e.WindowActivationState != WindowActivationState.Deactivated;
        DevicesPageControl.Initialize(_vault, OnSessionEnded);
        Closed += (_, _) =>
        {
            InstallDownloadedUpdateOnClose();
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
        SignInView.Visibility = Visibility.Collapsed;
        VaultView.Visibility = Visibility.Visible;
        SettingsPage.Visibility = Visibility.Visible;
        FilesPage.Visibility = Visibility.Collapsed;
        TrashPage.Visibility = Visibility.Collapsed;
        SharedLinksPage.Visibility = Visibility.Collapsed;
        DevicesPageControl.Visibility = Visibility.Collapsed;
        _ = DevicesPageControl.RegisterThisDeviceAsync();
        MainNavigation.SelectedItem = SettingsNavItem;
        UpdateActionButtons();
    }

    private void OnSessionEnded()
    {
        AppSettingsService.SetSavedSession(_settings, null);
        AppSettingsService.Save(_settings);
        ShowSignInView();
        SetAuthStatus(InfoBarSeverity.Warning, "Signed out", "Sign in again with your email and password.");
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
        ForgotPasswordButton.Visibility = createAccount ? Visibility.Collapsed : Visibility.Visible;
        OlderVaultButton.Visibility = createAccount ? Visibility.Collapsed : Visibility.Visible;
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

    private async void OnForgotPasswordClick(object sender, RoutedEventArgs e)
    {
        var dialog = new RecoverAccountDialog(AuthEmailBox.Text ?? _settings.Email)
        {
            XamlRoot = Content.XamlRoot,
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary)
        {
            return;
        }

        var email = dialog.Email;
        var recoveryKey = dialog.RecoveryKey;
        var newPassword = dialog.NewPassword;
        if (string.IsNullOrWhiteSpace(email) || !email.Contains('@') ||
            string.IsNullOrWhiteSpace(recoveryKey))
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Missing information", "Enter your email and recovery key.");
            return;
        }
        if (newPassword.Length < 8)
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Password Too Short", "Use at least 8 characters for the new password.");
            return;
        }
        if (!string.Equals(newPassword, dialog.ConfirmPassword, StringComparison.Ordinal))
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Passwords Do Not Match", "Re-enter the same new password.");
            return;
        }

        SetAuthBusy(true);
        try
        {
            var signedIn = await _vault.RecoverAccountAsync(
                AuthServerUrlBox.Text.Trim(),
                email,
                recoveryKey,
                newPassword);
            await CompleteSignInAsync(
                AuthServerUrlBox.Text.Trim(),
                signedIn,
                KeepSignedInCheckBox.IsChecked == true);
            SetAuthStatus(
                InfoBarSeverity.Success,
                "Password recovered",
                "Your password was changed and you are signed in.");
        }
        catch (Exception ex)
        {
            SetAuthStatus(InfoBarSeverity.Error, "Could not recover account", DriveVaultService.FormatError(ex));
        }
        finally
        {
            SetAuthBusy(false);
        }
    }

    private async void OnOlderVaultClick(object sender, RoutedEventArgs e)
    {
        var dialog = new UpgradeVaultDialog(AuthEmailBox.Text ?? _settings.Email)
        {
            XamlRoot = Content.XamlRoot,
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary)
        {
            return;
        }

        if (string.IsNullOrWhiteSpace(dialog.ApiToken) ||
            string.IsNullOrEmpty(dialog.VaultPassword) ||
            string.IsNullOrWhiteSpace(dialog.Email) ||
            !dialog.Email.Contains('@'))
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Missing information", "Enter the API token, older vault password, and email.");
            return;
        }
        if (dialog.NewPassword.Length < 8)
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Password Too Short", "Use at least 8 characters for the new password.");
            return;
        }
        if (!string.Equals(dialog.NewPassword, dialog.ConfirmPassword, StringComparison.Ordinal))
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Passwords Do Not Match", "Re-enter the same new password.");
            return;
        }

        SetAuthBusy(true);
        try
        {
            var signedIn = await _vault.UpgradeVaultAsync(
                AuthServerUrlBox.Text.Trim(),
                dialog.ApiToken,
                dialog.VaultPassword,
                dialog.Email,
                dialog.NewPassword);
            await CompleteSignInAsync(
                AuthServerUrlBox.Text.Trim(),
                signedIn,
                KeepSignedInCheckBox.IsChecked == true);
            SetStatus(InfoBarSeverity.Success, "Vault upgraded", "Your older vault is now part of this account.");
        }
        catch (Exception ex)
        {
            SetAuthStatus(InfoBarSeverity.Error, "Could not upgrade vault", DriveVaultService.FormatError(ex));
        }
        finally
        {
            SetAuthBusy(false);
        }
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

        var tag = item.Tag as string;
        SettingsPage.Visibility = string.Equals(tag, "Settings", StringComparison.Ordinal)
            ? Visibility.Visible
            : Visibility.Collapsed;
        FilesPage.Visibility = string.Equals(tag, "Files", StringComparison.Ordinal)
            ? Visibility.Visible
            : Visibility.Collapsed;
        TrashPage.Visibility = string.Equals(tag, "Trash", StringComparison.Ordinal)
            ? Visibility.Visible
            : Visibility.Collapsed;
        if (string.Equals(tag, "Trash", StringComparison.Ordinal))
        {
            _ = TrashPageControl.RefreshAsync();
        }
        SharedLinksPage.Visibility = string.Equals(tag, "SharedLinks", StringComparison.Ordinal)
            ? Visibility.Visible
            : Visibility.Collapsed;

        if (SharedLinksPage.Visibility == Visibility.Visible)
        {
            _ = SharedLinksPage.LoadAsync();
        }
        DevicesPageControl.Visibility = tag == "Devices" ? Visibility.Visible : Visibility.Collapsed;
        if (tag == "Devices") _ = DevicesPageControl.LoadAsync();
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

            // The account exists from here on, so nothing below may stop the sign-in.
            string? recoveryKeyProblem = null;
            if (_createAccountMode)
            {
                try
                {
                    var recoveryKey = await _vault.CreateRecoveryKeyAsync(
                        serverUrl,
                        signedIn.SessionToken,
                        email,
                        password);
                    var keyDialog = new RecoveryKeyDialog(recoveryKey, AppWindow.Id)
                    {
                        XamlRoot = Content.XamlRoot,
                    };
                    if (await keyDialog.ShowAsync() != ContentDialogResult.Primary)
                    {
                        recoveryKeyProblem = "You closed it without confirming that you saved it.";
                    }
                }
                catch (Exception ex)
                {
                    recoveryKeyProblem = DriveVaultService.FormatError(ex);
                }
            }

            await CompleteSignInAsync(serverUrl, signedIn, keepSignedIn);
            if (recoveryKeyProblem is not null)
            {
                SetStatus(
                    InfoBarSeverity.Warning,
                    "Account created, but you have no recovery key",
                    $"{recoveryKeyProblem} Choose \"New recovery key\" in Settings: without one, a forgotten password cannot be reset.");
            }
            else
            {
                SetStatus(
                    InfoBarSeverity.Success,
                    _createAccountMode ? "Account created" : "Signed in",
                    _createAccountMode
                        ? "Your account is ready."
                        : $"Loaded {_items.Count} item(s).");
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

    private async Task CompleteSignInAsync(
        string serverUrl,
        SignedInResult signedIn,
        bool keepSignedIn)
    {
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
        if (keepSignedIn)
        {
            await StartExplorerFolderAsync(serverUrl, signedIn.SessionToken, signedIn.KekBase64);
        }
    }

    private async void OnChangePasswordClick(object sender, RoutedEventArgs e)
    {
        var dialog = new ChangePasswordDialog
        {
            XamlRoot = Content.XamlRoot,
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary)
        {
            return;
        }
        if (dialog.CurrentPassword.Length == 0)
        {
            SetStatus(InfoBarSeverity.Warning, "Current password required", "Enter your current password.");
            return;
        }
        if (dialog.NewPassword.Length < 8)
        {
            SetStatus(InfoBarSeverity.Warning, "Password Too Short", "Use at least 8 characters for the new password.");
            return;
        }
        if (!string.Equals(dialog.NewPassword, dialog.ConfirmPassword, StringComparison.Ordinal))
        {
            SetStatus(InfoBarSeverity.Warning, "Passwords Do Not Match", "Re-enter the same new password.");
            return;
        }

        await RunBusyAsync("Changing password...", async () =>
        {
            var email = _vault.SignedInEmail ?? _settings.Email;
            var signedIn = await _vault.ChangePasswordAsync(
                _settings.ServerUrl,
                _vault.SessionToken ??
                    throw new InvalidOperationException("No active session is available."),
                email,
                dialog.CurrentPassword,
                dialog.NewPassword);
            await CompleteSignInAsync(_settings.ServerUrl, signedIn, _settings.KeepSignedIn);
            SetStatus(InfoBarSeverity.Success, "Password changed", "The new password is active. Other devices were signed out.");
        });
    }

    private async void OnNewRecoveryKeyClick(object sender, RoutedEventArgs e)
    {
        var passwordDialog = new RecoveryPasswordDialog
        {
            XamlRoot = Content.XamlRoot,
        };
        if (await passwordDialog.ShowAsync() != ContentDialogResult.Primary)
        {
            return;
        }
        if (string.IsNullOrEmpty(passwordDialog.CurrentPassword))
        {
            SetStatus(InfoBarSeverity.Warning, "Password required", "Enter your current password.");
            return;
        }

        await RunBusyAsync("Creating recovery key...", async () =>
        {
            var sessionToken = _vault.SessionToken ??
                throw new InvalidOperationException("No active session is available.");
            var email = _vault.SignedInEmail ?? _settings.Email;
            var recoveryKey = await _vault.CreateRecoveryKeyAsync(
                _settings.ServerUrl,
                sessionToken,
                email,
                passwordDialog.CurrentPassword);
            var keyDialog = new RecoveryKeyDialog(recoveryKey, AppWindow.Id)
            {
                XamlRoot = Content.XamlRoot,
            };
            if (await keyDialog.ShowAsync() != ContentDialogResult.Primary)
            {
                return;
            }
            SetStatus(InfoBarSeverity.Success, "Recovery key saved", "Your previous recovery key was replaced.");
        });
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
        ForgotPasswordButton.IsEnabled = !busy;
        OlderVaultButton.IsEnabled = !busy;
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

    private async void OnVersionHistoryClick(object sender, RoutedEventArgs e)
    {
        if (FilesListView.SelectedItem is not DriveItemViewModel selected || selected.IsDir)
        {
            return;
        }

        var dialog = new VersionsDialog(_vault, selected.NodeId, selected.Name)
        {
            XamlRoot = Content.XamlRoot,
        };
        var result = await dialog.ShowAsync();
        if (result == ContentDialogResult.Primary)
        {
            await LoadNodesInternalAsync();
        }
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

    private async void OnShareLinkClick(object sender, RoutedEventArgs e)
    {
        if (FilesListView.SelectedItem is not DriveItemViewModel selected || selected.IsDir)
        {
            return;
        }

        var dialog = new ShareLinkDialog(selected.Name, selected.NodeId, _vault)
        {
            XamlRoot = Content.XamlRoot,
        };
        await dialog.ShowAsync();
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
        VersionsButton.IsEnabled = ready && selected is { IsDir: false };
        DeleteButton.IsEnabled = ready && selected is not null;
        ShareButton.IsEnabled = ready && selected is { IsDir: false };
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

            var lastCheck = DateTimeOffset.UtcNow;
            using var timer = new PeriodicTimer(TimeSpan.FromSeconds(30));
            while (await timer.WaitForNextTickAsync(ct))
            {
                if (UpdateIsReady && WindowIsIdle())
                {
                    // Not tried again if it fails; the button stays for that.
                    var installer = _downloadedInstallerPath!;
                    _downloadedInstallerPath = null;
                    AutoUpdateService.LaunchSilentInstaller(installer);
                    Application.Current.Exit();
                    return;
                }

                if (_settings.AutoCheckUpdates && DateTimeOffset.UtcNow - lastCheck > TimeSpan.FromHours(4))
                {
                    lastCheck = DateTimeOffset.UtcNow;
                    await CheckForUpdatesInternalAsync(interactive: false, ct);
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
            AutoUpdateService.LaunchSilentInstaller(_downloadedInstallerPath!, openAppAfterwards: false);
        }
        catch
        {
            // The tray program tries again later.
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
                "It installs by itself when you are not using this window, or now with the button.",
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

            var installer = _downloadedInstallerPath;
            _downloadedInstallerPath = null;
            AutoUpdateService.LaunchSilentInstaller(installer);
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
            OnContent = "On (at startup and every 4 hours)",
            OffContent = "Off",
            IsOn = _settings.AutoCheckUpdates,
        };

        var autoDownloadToggle = new ToggleSwitch
        {
            Header = "Install updates automatically",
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
