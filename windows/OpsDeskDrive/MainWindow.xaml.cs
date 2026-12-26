using System.Diagnostics;
using System.Text.Json;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;
using Windows.Graphics;
using Windows.System;

namespace OpsDeskDrive;

public sealed partial class MainWindow : Window
{
    private readonly DriveVaultService _vault = new();
    private readonly AppSettings _settings;
    private readonly CancellationTokenSource _lifecycleCts = new();
    private bool _windowIsActive;
    private bool _createAccountMode;
    private bool _isBusy;

    public MainWindow(bool forceOnboardingForSmokeTest = false)
    {
        InitializeComponent();
        InitializeUndo();
        RootGrid.Loaded += (_, _) => AccessibilityService.Configure(RootGrid);

        if (MicaController.IsSupported())
        {
            SystemBackdrop = new MicaBackdrop();
        }

        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        AppWindow.Title = "OpsDesk Drive";
        AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "OpsDeskDrive.ico"));
        _settings = AppSettingsService.Load();
        WindowMemoryService.Restore(this, _settings);
        AuthServerUrlBox.Text = _settings.ServerUrl;
        AuthEmailBox.Text = _settings.Email;
        KeepSignedInCheckBox.IsChecked = _settings.KeepSignedIn;

        AutoUpdateToggle.IsOn = _settings.AutoDownloadUpdates;
        FilesListView.ItemsSource = _shown;
        InitializeFilesGrid();
        ShowFolder(null);
        InitDetailsPane();
        SyncCard.HeadlineChanged += headline => SyncLineText.Text = headline;
        StorageUsageFooter.Vault = _vault;
        AboutSectionControl.SetVersion(AutoUpdateService.GetCurrentVersionString());
        AboutSectionControl.CheckForUpdatesRequested += async (_, _) =>
            await CheckForUpdatesAsync(interactive: true, _lifecycleCts.Token);
        TrashPageControl.Initialize(_vault, OnSessionEnded);
        TransfersPanelControl.Initialize(_vault, OnSessionEnded, OnTransferFinished);
        SharedLinksPage.Initialize(_vault, OnSessionEnded);
        FileRequestsPageControl.Initialize(_vault, () => _settings.ServerUrl, OnSessionEnded);
        StarredPageControl.Initialize(_vault);
        InitializeRecentPage();
        Activated += (_, e) =>
        {
            _windowIsActive = e.WindowActivationState != WindowActivationState.Deactivated;
            if (_windowIsActive)
            {
                _ = ReloadQuietlyAsync();
            }
        };
        DevicesPageControl.Initialize(_vault, OnSessionEnded);
        RetentionCardControl.Initialize(_vault, OnSessionEnded);
        ActivityPageControl.Initialize(_vault, OnSessionEnded);
        ConflictsPageControl.Initialize(_vault, OnSessionEnded);
        ImportPageControl.Initialize(_vault, AppWindow.Id, OnSessionEnded);
        CleanUpPageControl.Initialize(_vault, OnSessionEnded);
        Closed += (_, _) =>
        {
            WindowMemoryService.Save(this, _settings);
            ImportPageControl.CancelImport();
            TransfersPanelControl.StopAll();
            FilesGrid.Dispose();
            InstallDownloadedUpdateOnClose();
            _lifecycleCts.Cancel();
            _lifecycleCts.Dispose();
            _vault.Dispose();
        };

        ShowSignInView();
        ShowUpdateState(UpdateState.Idle);

        if (!forceOnboardingForSmokeTest)
        {
            ShowUpdatedBannerOnce();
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
            UpdateButton is null || RestartToUpdateButton is null)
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

    /// <summary>Sizes are in the units pages are laid out in, so that they suit any display scale.</summary>
    private void ResizeForScreen(int width, int height)
    {
        try
        {
            var scale = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this)) / 96.0;
            var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Nearest).WorkArea;
            AppWindow.Resize(new SizeInt32(
                Math.Min((int)(width * scale), area.Width),
                Math.Min((int)(height * scale), area.Height)));
            if (AppWindow.Presenter is OverlappedPresenter presenter)
            {
                presenter.PreferredMinimumWidth = (int)(820 * scale);
                presenter.PreferredMinimumHeight = (int)(560 * scale);
            }
        }
        catch
        {
            // Keep the size Windows chose.
        }
    }

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr window);

    // -------------------------------------------------------------------------
    // Sign-in and session restore
    // -------------------------------------------------------------------------

    private void ShowSignInView()
    {
        ShowView(SignInView);
        ImportPageControl.CancelImport();
        FileRequestsPageControl.ResetSession();
        TransfersPanelControl.StopAll();
        AuthPasswordBox.Password = string.Empty;
        AuthConfirmPasswordBox.Password = string.Empty;
        SetStatus(null);
        ClearUndoState();
        // Nothing of the account may stay readable behind the sign-in page.
        ClearFiles();
        RecentPageControl.Clear();
        SearchBox.Text = string.Empty;
    }

    private void ShowView(FrameworkElement view)
    {
        foreach (var each in new FrameworkElement[] { SignInView, RestoringView, VaultView })
        {
            each.Visibility = each == view ? Visibility.Visible : Visibility.Collapsed;
        }
        SearchBox.Visibility = VaultView.Visibility;
        if (view != VaultView)
        {
            AppTitleBar.IsBackButtonVisible = false;
        }
    }

    private void ShowVaultView(string email)
    {
        AccountText.Text = email;
        FolderLocationText.Text = GetFolderLocation();
        ShowView(VaultView);
        MainNavigation.SelectedItem ??= FilesNavItem;
        _ = StorageUsageFooter.LoadAsync();
        _ = DevicesPageControl.RegisterThisDeviceAsync();
        UpdateActionButtons();
    }

    private void OnAuthKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Enter && AuthSubmitButton.IsEnabled)
        {
            e.Handled = true;
            OnAuthSubmitClick(sender, e);
        }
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
            ShowView(RestoringView);
            try
            {
                await _vault.RestoreSessionAsync(
                    _settings.ServerUrl,
                    saved.SessionToken,
                    saved.Email,
                    saved.KekBase64);
                await LoadNodesInternalAsync();
                ShowVaultView(saved.Email);
                ApplyPendingActivation();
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
                    ErrorText.FormatError(ex));
            }
            finally
            {
                SetAuthBusy(false);
                if (RestoringView.Visibility == Visibility.Visible)
                {
                    ShowView(SignInView);
                }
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
        var dialog = new RecoverAccountDialog(AuthEmailBox.Text);
        var server = AuthServerUrlBox.Text.Trim();
        RecoveryOutcomeViewModel? outcome = null;
        if (await dialog.AskAsync(Content.XamlRoot, async () =>
        {
            outcome = await _vault.RecoverAccountWithNoticeAsync(
                server,
                dialog.Email,
                dialog.RecoveryKey,
                dialog.NewPassword);
            await CompleteSignInAsync(
                server,
                outcome.Session,
                KeepSignedInCheckBox.IsChecked == true);
        }))
        {
            SetStatus(
                outcome?.TwoStepDisabled == true
                    ? InfoBarSeverity.Warning
                    : InfoBarSeverity.Success,
                "Password changed",
                outcome?.Notice ?? "You are signed in with the new one.");
        }
    }

    private async void OnOlderVaultClick(object sender, RoutedEventArgs e)
    {
        var dialog = new UpgradeVaultDialog(AuthEmailBox.Text);
        var server = AuthServerUrlBox.Text.Trim();
        if (await dialog.AskAsync(Content.XamlRoot, async () => await CompleteSignInAsync(
            server,
            await _vault.UpgradeVaultAsync(
                server, dialog.ApiToken, dialog.VaultPassword, dialog.Email, dialog.NewPassword),
            KeepSignedInCheckBox.IsChecked == true)))
        {
            SetStatus(InfoBarSeverity.Success, "Vault brought in", "Its files now belong to this account.");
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
        if (sender.SelectedItem is NavigationViewItem { Tag: string page })
        {
            ShowPage(page);
        }
    }

    private void ShowPage(string page)
    {
        if (page is "Import" or "Conflicts")
        {
            // These are opened from Settings, which can then be chosen again to go back.
            MainNavigation.SelectedItem = null;
        }
        FilesPage.Visibility = VisibleIf(page == "Files");
        RecentPageControl.Visibility = VisibleIf(page == "Recent");
        FilesGrid.SetPageVisible(page == "Files");
        StarredPageControl.Visibility = VisibleIf(page == "Starred");
        SharedLinksPage.Visibility = VisibleIf(page == "SharedLinks");
        FileRequestsPageControl.Visibility = VisibleIf(page == "FileRequests");
        DevicesPageControl.Visibility = VisibleIf(page == "Devices");
        ActivityPageControl.Visibility = VisibleIf(page == "Activity");
        ConflictsPageControl.Visibility = VisibleIf(page == "Conflicts");
        ImportPageControl.Visibility = VisibleIf(page == "Import");
        CleanUpPageControl.Visibility = VisibleIf(page == "CleanUp");
        TrashPage.Visibility = VisibleIf(page == "Trash");
        SettingsPage.Visibility = VisibleIf(page == "Settings");
        AppTitleBar.IsBackButtonVisible = page == "Files" && _folder is not null;

        // The sample pages for pictures have no server to ask.
        if (!_vault.IsConnected)
        {
            return;
        }
        switch (page)
        {
            case "Files":
                _ = ReloadQuietlyAsync();
                break;
            case "Recent":
                _ = RecentPageControl.LoadAsync();
                break;
            case "Starred":
                _ = StarredPageControl.LoadAsync();
                break;
            case "SharedLinks":
                _ = SharedLinksPage.LoadAsync();
                break;
            case "FileRequests":
                _ = FileRequestsPageControl.LoadAsync();
                break;
            case "Devices":
                _ = DevicesPageControl.LoadAsync();
                break;
            case "Activity":
                _ = ActivityPageControl.LoadAsync();
                break;
            case "Conflicts":
                _ = ConflictsPageControl.LoadAsync();
                break;
            case "Trash":
                _ = TrashPageControl.RefreshAsync();
                break;
            case "Settings":
                _ = RefreshTwoStepStatusAsync();
                _ = RetentionCardControl.RefreshAsync();
                break;
        }
    }

    private static Visibility VisibleIf(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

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
            SetStatus(InfoBarSeverity.Error, "Could not open folder", ErrorText.FormatError(ex));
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
            SetAuthStatus(InfoBarSeverity.Error, "Cannot reach server", ErrorText.FormatError(ex));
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

        var check = DriveVaultService.CheckServerUrl(serverUrl);
        if (!check.IsValid)
        {
            ServerPanel.Visibility = Visibility.Visible;
            SetAuthStatus(InfoBarSeverity.Warning, "Check the server address", check.ErrorMessage ?? "It should start with https://.");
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
                : null;
            if (!_createAccountMode)
            {
                var begin = await _vault.BeginTwoStepSignInAsync(serverUrl, email, password);
                if (begin.TwoStepRequired)
                {
                    var dialog = new TwoStepSignInDialog();
                    if (!await dialog.AskAsync(Content.XamlRoot, async () =>
                    {
                        signedIn = await _vault.CompleteTwoStepSignInAsync(
                            serverUrl,
                            email,
                            password,
                            begin.ChallengeToken
                                ?? throw new InvalidOperationException("The sign-in challenge was missing."),
                            dialog.Code);
                    }))
                    {
                        return;
                    }
                }
                else
                {
                    signedIn = begin.Session;
                }
            }

            if (signedIn is null)
            {
                throw new InvalidOperationException("The sign-in server returned no session.");
            }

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
                    if (await DialogForm.ShowAsync(keyDialog) != ContentDialogResult.Primary)
                    {
                        recoveryKeyProblem = "You closed it without confirming that you saved it.";
                    }
                }
                catch (Exception ex)
                {
                    recoveryKeyProblem = ErrorText.FormatError(ex);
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
            else if (_createAccountMode)
            {
                SetStatus(InfoBarSeverity.Success, "Account created", "Your account is ready.");
            }
        }
        catch (Exception ex)
        {
            SetAuthStatus(
                InfoBarSeverity.Error,
                _createAccountMode ? "Could not create account" : "Sign-in failed",
                ErrorText.FormatError(ex));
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
            SetStatus(InfoBarSeverity.Warning, "Signed in, but not in File Explorer", ErrorText.FormatError(ex));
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
        ApplyPendingActivation();
        if (keepSignedIn)
        {
            await StartExplorerFolderAsync(serverUrl, signedIn.SessionToken, signedIn.KekBase64);
        }
        await WelcomeStepsService.ShowOnceAsync(_settings, Content.XamlRoot);
    }

    private async void OnChangePasswordClick(object sender, RoutedEventArgs e)
    {
        var dialog = new ChangePasswordDialog();
        if (await dialog.AskAsync(Content.XamlRoot, async () =>
        {
            var signedIn = await _vault.ChangePasswordAsync(
                _settings.ServerUrl,
                _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
                _vault.SignedInEmail ?? _settings.Email,
                dialog.CurrentPassword,
                dialog.NewPassword);
            await CompleteSignInAsync(_settings.ServerUrl, signedIn, _settings.KeepSignedIn);
        }))
        {
            SetStatus(InfoBarSeverity.Success, "Password changed", "Your other devices were signed out.");
        }
    }

    private async void OnNewRecoveryKeyClick(object sender, RoutedEventArgs e)
    {
        var dialog = new NewRecoveryKeyDialog();
        var key = string.Empty;
        if (await dialog.AskAsync(Content.XamlRoot, async () => key = await _vault.CreateRecoveryKeyAsync(
            _settings.ServerUrl,
            _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
            _vault.SignedInEmail ?? _settings.Email,
            dialog.CurrentPassword)))
        {
            // The old key no longer works, so this one must not be lost: Esc does not close it.
            await DialogForm.ShowAsync(new RecoveryKeyDialog(key, AppWindow.Id) { XamlRoot = Content.XamlRoot });
        }
    }

    private async void OnSaveProblemReportClick(object sender, RoutedEventArgs e)
    {
        await ProblemReportDialog.ShowReportAsync(Content.XamlRoot, AppWindow.Id);
    }

    private async void OnSignOutClick(object sender, RoutedEventArgs e)
    {
        if (_isBusy || ImportPageControl.IsBusy)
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
                SetStatus(InfoBarSeverity.Error, "Could not sign out", ErrorText.FormatError(ex));
                return;
            }
            await TransfersPanelControl.StopAllAsync();
            await _vault.SignOutAsync();
            AppSettingsService.SetSavedSession(_settings, null);
            AppSettingsService.Save(_settings);
            MainNavigation.SelectedItem = null;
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
}
