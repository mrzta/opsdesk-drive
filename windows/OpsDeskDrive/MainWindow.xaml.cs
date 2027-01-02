using System.Diagnostics;
using System.Text.Json;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.Windows.Storage.Pickers;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;
using Windows.Graphics;
using Windows.System;

namespace OpsDeskDrive;

public sealed partial class MainWindow : Window
{
    private readonly DriveVaultService _vault = new();
    private readonly AppSettings _settings;
    private readonly PhotoSearchService _photoSearch;
    private readonly CancellationTokenSource _lifecycleCts = new();
    private bool _windowIsActive;
    private string? _trustedServer;
    private bool _isBusy;

    public MainWindow(bool forceOnboardingForSmokeTest = false)
    {
        InitializeComponent();
        _photoSearch = new PhotoSearchService(_vault);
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
        AuthServerUrlBox.Text = ServerAddress.Shown(_settings.ServerUrl);
        _trustedServer = _settings.ServerUrl;
        AuthEmailBox.Text = _settings.Email;
        KeepSignedInCheckBox.IsChecked = _settings.KeepSignedIn;

        AutoUpdateToggle.IsOn = _settings.AutoDownloadUpdates;
        FilesListView.ItemsSource = _shown;
        InitializeFilesGrid();
        ShowFolder(null);
        InitDetailsPane();
        SyncCard.HeadlineChanged += headline => SyncLineText.Text = headline;
        SyncCard.OlderCopyChosen = () => RunBusyAsync("Checking the server", async () =>
        {
            if (await GoOnWithOlderCopyAsync())
            {
                await LoadNodesInternalAsync();
            }
        });
        StorageUsageFooter.Vault = _vault;
        AboutSectionControl.SetVersion(AutoUpdateService.GetCurrentVersionString());
        if (PackageService.IsStoreVersion)
        {
            UpdatesHeading.Visibility = Visibility.Collapsed;
            UpdatesCard.Visibility = Visibility.Collapsed;
            // It would ask GitHub.
            UpdatedBanner.ActionButton = null;
        }
        TrashPageControl.Initialize(_vault, OnSessionEnded);
        TransfersPanelControl.Initialize(_vault, OnSessionEnded, OnTransferFinished);
        SharedLinksPage.Initialize(_vault, OnSessionEnded);
        FileRequestsPageControl.Initialize(_vault, OnSessionEnded);
        StarredPageControl.Initialize(_vault, OnSessionEnded);
        SharedFoldersPageControl.Initialize(
            _vault, TransfersPanelControl, AppWindow.Id, () => _settings.ServerUrl, OnSessionEnded);
        InitializeRecentPage();
        InitializePhotos();
        Activated += (_, e) =>
        {
            _windowIsActive = e.WindowActivationState != WindowActivationState.Deactivated;
            if (_windowIsActive)
            {
                // Looking at the window is no reason to load everything again and again.
                if (FilesPage.Visibility == Visibility.Visible)
                {
                    _ = ReloadQuietlyAsync(TimeSpan.FromSeconds(60));
                }
                else if (PhotosPageControl.Visibility == Visibility.Visible)
                {
                    _ = PhotosPageControl.LoadAsync();
                }
            }
        };
        DevicesPageControl.Initialize(_vault, OnSessionEnded);
        RetentionCardControl.Initialize(_vault, OnSessionEnded);
        PhotoSearchCardControl.Initialize(_photoSearch, _settings);
        ActivityPageControl.Initialize(_vault, OnSessionEnded);
        PeoplePageControl.Initialize(_vault, () => _settings.ServerUrl);
        // It asks the server only while somebody can see it.
        VisibilityChanged += (_, _) => PeoplePageControl.SetWindowVisible(IsSeen());
        AppWindow.Changed += (_, _) => PeoplePageControl.SetWindowVisible(IsSeen());
        StorageUsageFooter.AdminKnown += admin => PeopleNavItem.Visibility = VisibleIf(admin);
        ImportPageControl.Initialize(_vault, AppWindow.Id, OnSessionEnded);
        CleanUpPageControl.Initialize(_vault, OnSessionEnded);
        BackupPageControl.Initialize(() => PickPathAsync(
            async () => (await new FolderPicker(AppWindow.Id).PickSingleFolderAsync())?.Path));
        Closed += (_, _) =>
        {
            WindowMemoryService.Save(this, _settings);
            ImportPageControl.CancelImport();
            TransfersPanelControl.StopAll();
            FilesGrid.Dispose();
            InstallDownloadedUpdateOnClose();
            _lifecycleCts.Cancel();
            _lifecycleCts.Dispose();
            _photoSearch.Dispose();
            _vault.Dispose();
            AppEventLog.Shutdown();
        };

        ShowSignInView();
        ShowUpdateState(UpdateState.Idle);

        if (!forceOnboardingForSmokeTest)
        {
            ShowUpdatedBannerOnce();
            _ = InitializeSessionOnStartupAsync();
            if (_settings.AutoCheckUpdates && !PackageService.IsStoreVersion)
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
        _ = new FolderPicker(AppWindow.Id);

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
        SharedFoldersPageControl.ResetSession();
        AuthPasswordBox.Password = string.Empty;
        SetStatus(null);
        ClearUndoState();
        // Nothing of the account may stay readable behind the sign-in page.
        _photoSearch.Stop();
        ClearPhotos();
        ClearFiles();
        RecentPageControl.Clear();
        StarredPageControl.Clear();
        SharedLinksPage.Clear();
        ActivityPageControl.Clear();
        PeoplePageControl.Clear();
        DevicesPageControl.Clear();
        CleanUpPageControl.Clear();
        TrashPageControl.Clear();
        SyncCard.Stop();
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
        PeopleNavItem.Visibility = Visibility.Collapsed;
        PeoplePageControl.Clear();
        if (PeoplePageControl.Visibility == Visibility.Visible)
        {
            // It stayed open while somebody signed in again, who may not be the admin.
            MainNavigation.SelectedItem = FilesNavItem;
        }
        FolderLocationText.Text = GetFolderLocation();
        ShowView(VaultView);
        MainNavigation.SelectedItem ??= FilesNavItem;
        SyncCard.Watch(SettingsPage.Visibility == Visibility.Visible);
        _ = StorageUsageFooter.LoadAsync();
        _ = DevicesPageControl.RegisterThisDeviceAsync();
        _ = _photoPreviews?.KeepOnThisPcAsync();
        if (PhotosPageControl.Visibility == Visibility.Visible)
        {
            // It stayed open while somebody signed in again.
            _ = PhotosPageControl.LoadAsync();
        }
        if (_settings.PhotoSearch)
        {
            _photoSearch.Start();
        }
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
        AppEventLog.Current.LogSignOutResult(SignOutOutcome.SessionExpired);
        AppSettingsService.SetSavedSession(_settings, null);
        AppSettingsService.Save(_settings);
        ShowSignInView();
        AccountText.Text = string.Empty;
        _vault.Dispose();
        SetAuthStatus(InfoBarSeverity.Warning, "Signed out", "Sign in again with your username and password.");
    }

    /// <summary>A new server lets in only the person who set it up.</summary>
    private void SayServerIsNew() =>
        SetAuthStatus(
            InfoBarSeverity.Informational,
            "This server is new",
            "Sign in with the username and starting password that its setup showed.");

    private async Task InitializeSessionOnStartupAsync()
    {
        var saved = _settings.KeepSignedIn ? AppSettingsService.GetSavedSession(_settings) : null;
        if (saved is not null)
        {
            SetAuthBusy(true);
            ShowView(RestoringView);
            string? sessionToken = null;
            try
            {
                await _vault.RestoreSessionAsync(
                    _settings.ServerUrl,
                    saved.SessionToken,
                    saved.Email,
                    saved.KekBase64);
                sessionToken = _vault.SessionToken;
                // The vault is shown at once; the list arrives under its loading ring.
                SetFilesLoading(true);
                try
                {
                    var loading = LoadNodesInternalAsync();
                    ShowVaultView(saved.Email);
                    await loading;
                }
                finally
                {
                    SetFilesLoading(false);
                }
                // Signed out while the first load ran: nothing of that account may be shown.
                if (_vault.SessionToken != sessionToken)
                {
                    return;
                }
                ApplyPendingActivation();
                AppEventLog.Current.LogSignInResult(SignInOutcome.Succeeded, SignInFlow.RestoreSession);
                await StartExplorerFolderAsync(_settings.ServerUrl, saved.SessionToken, saved.KekBase64);
                return;
            }
            catch (Exception) when (sessionToken is not null && _vault.SessionToken != sessionToken)
            {
                // Signed out, or in to another account, while the list was loading.
            }
            catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
            {
                AppEventLog.Current.LogSignInResult(SignInOutcome.Unauthorized, SignInFlow.RestoreSession, ex);
                AppSettingsService.SetSavedSession(_settings, null);
                AppSettingsService.Save(_settings);
                ShowSignInView();
                SetAuthStatus(
                    InfoBarSeverity.Informational,
                    "Session expired",
                    "Enter your password to sign in again.");
            }
            catch (Exception ex)
            {
                if (SafeExceptionInspector.IsOffline(ex))
                {
                    AppEventLog.Current.LogOfflineDetected(OfflineOperation.Auth);
                }
                AppEventLog.Current.LogSignInResult(SignInOutcome.Failed, SignInFlow.RestoreSession, ex);
                ShowSignInView();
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

        try
        {
            var status = await DriveVaultService.CheckServerAuthStatusAsync(_settings.ServerUrl);
            if (!status.HasUsers)
            {
                SayServerIsNew();
            }
        }
        catch
        {
            ServerPanel.Visibility = Visibility.Visible;
        }
    }

    private async void OnForgotPasswordClick(object sender, RoutedEventArgs e)
    {
        if (await ConfirmCertificateAsync(
            ServerAddress.WithTrust(AuthServerUrlBox.Text, _trustedServer)) is not { } server)
        {
            return;
        }
        var dialog = new RecoverAccountDialog(AuthEmailBox.Text);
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
            AppEventLog.Current.LogSignInResult(SignInOutcome.Succeeded, SignInFlow.Recovery);
            AppEventLog.Current.LogSettingChanged(SettingKey.Password);
            SetStatus(
                outcome?.TwoStepDisabled == true
                    ? InfoBarSeverity.Warning
                    : InfoBarSeverity.Success,
                "Password changed",
                outcome?.Notice ?? "You are signed in with the new one.");
            await WelcomeStepsService.ShowOnceAsync(_settings, Content.XamlRoot);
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
        if (page is "Import")
        {
            // This is opened from Settings, which can then be chosen again to go back.
            MainNavigation.SelectedItem = null;
        }
        FilesPage.Visibility = VisibleIf(page == "Files");
        var photosWereShown = PhotosPageControl.Visibility == Visibility.Visible;
        PhotosPageControl.Visibility = VisibleIf(page == "Photos");
        if (photosWereShown != (page == "Photos"))
        {
            // The same box searches either the files or the photos. The page that is left has to know, too.
            var searched = SearchBox.Text.Length > 0;
            SearchBox.Text = string.Empty;
            PhotosPageControl.Search(string.Empty);
            if (searched && page == "Photos")
            {
                ShowFolder(_folder);
            }
            SearchBox.PlaceholderText = page == "Photos" ? "Search your photos" : "Search in Drive";
        }
        RecentPageControl.Visibility = VisibleIf(page == "Recent");
        FilesGrid.SetPageVisible(page == "Files");
        StarredPageControl.Visibility = VisibleIf(page == "Starred");
        SharedFoldersPageControl.Visibility = VisibleIf(page == "SharedFolders");
        SharedLinksPage.Visibility = VisibleIf(page == "SharedLinks");
        FileRequestsPageControl.Visibility = VisibleIf(page == "FileRequests");
        DevicesPageControl.Visibility = VisibleIf(page == "Devices");
        ActivityPageControl.Visibility = VisibleIf(page == "Activity");
        // Starts asking the server, and stops when another page is chosen.
        PeoplePageControl.SetVisible(page == "People");
        ImportPageControl.Visibility = VisibleIf(page == "Import");
        CleanUpPageControl.Visibility = VisibleIf(page == "CleanUp");
        TrashPage.Visibility = VisibleIf(page == "Trash");
        SettingsPage.Visibility = VisibleIf(page == "Settings");
        BackupPageControl.SetVisible(page == "Backup");
        AppTitleBar.IsBackButtonVisible = page == "Files" && _folder is not null;

        // The sample pages for pictures have no server to ask.
        if (!_vault.IsConnected)
        {
            return;
        }
        SyncCard.Watch(page == "Settings");
        switch (page)
        {
            case "Files":
                TakeTrashedFromFiles();
                _ = ReloadQuietlyAsync(TimeSpan.FromSeconds(10));
                break;
            case "Photos":
                _ = PhotosPageControl.LoadAsync();
                break;
            case "Recent":
                _ = RecentPageControl.LoadAsync();
                break;
            case "Starred":
                _ = StarredPageControl.LoadAsync();
                break;
            case "SharedFolders":
                _ = SharedFoldersPageControl.LoadAsync();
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
            case "Trash":
                _ = TrashPageControl.RefreshAsync();
                break;
            case "Settings":
                FolderLocationText.Text = GetFolderLocation();
                _ = RefreshTwoStepStatusAsync();
                _ = RetentionCardControl.RefreshAsync();
                break;
        }
    }

    /// <summary>Whether the window is on the screen, and not minimised or hidden.</summary>
    private bool IsSeen() =>
        AppWindow.IsVisible && AppWindow.Presenter is not OverlappedPresenter { State: OverlappedPresenterState.Minimized };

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
            AppEventLog.Current.LogActionFailed(AppAction.OpenFolder, ex);
            SetStatus(InfoBarSeverity.Error, "Could not open folder", ErrorText.FormatError(ex));
        }
    }

    /// <summary>Where the files of the signed-in account are on this PC.</summary>
    private static string GetFolderLocation()
    {
        if (SyncStatusService.Read()?.Folder is { Length: > 0 } current)
        {
            return current;
        }
        // Not connected yet. With more than one account there is no telling which folder it will be.
        try
        {
            using var document = JsonDocument.Parse(
                File.ReadAllText(Path.Combine(AppSettingsService.AppDataDir, "folders.json")));
            var folders = document.RootElement.EnumerateObject().ToList();
            if (folders is [{ Value.ValueKind: JsonValueKind.String } only] &&
                only.Value.GetString() is { Length: > 0 } path)
            {
                return path;
            }
        }
        catch
        {
            // Fall back to the standard folder name.
        }

        var userProfile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        return Path.Combine(userProfile, "OpsDesk Drive");
    }

    /// <summary>
    /// The address to use, or null when the person does not trust the server. Asks only about a server
    /// that made its own certificate, once.
    /// </summary>
    private async Task<string?> ConfirmCertificateAsync(string server)
    {
        if (await DriveVaultService.FindUnknownCertificateAsync(server) is not { } found)
        {
            return server;
        }

        var dialog = new ContentDialog
        {
            XamlRoot = Content.XamlRoot,
            Title = found.Changed ? "This server has changed" : "Is this your server?",
            Content = new TextBlock
            {
                TextWrapping = TextWrapping.Wrap,
                IsTextSelectionEnabled = true,
                Text = (found.Changed
                    ? "Its certificate is not the one you trusted. If nobody changed the server, somebody may be in between: choose Cancel."
                    : "It made its own certificate, so nobody else vouches for it. Compare this with the fingerprint that the server's installer showed:")
                    + $"\n\n{found.Fingerprint}",
            },
            PrimaryButtonText = "It is the same",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
        };
        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary)
        {
            return null;
        }
        _trustedServer = found.TrustedAddress;
        return found.TrustedAddress;
    }

    private async void OnCheckServerClick(object sender, RoutedEventArgs e)
    {
        var url = ServerAddress.WithTrust(AuthServerUrlBox.Text, _trustedServer);
        SetAuthBusy(true);
        try
        {
            if (await ConfirmCertificateAsync(url) is not { } confirmed)
            {
                return;
            }
            url = confirmed;
            var status = await DriveVaultService.CheckServerAuthStatusAsync(url);
            _settings.ServerUrl = url;
            AppSettingsService.Save(_settings);
            AppEventLog.Current.LogSettingChanged(SettingKey.ServerAddress);

            if (status.HasUsers)
            {
                SetAuthStatus(InfoBarSeverity.Success, "Server connected", "Sign in with your username and password.");
            }
            else
            {
                SayServerIsNew();
            }
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.SignIn, OfflineOperation.Auth, ex);
            SetAuthStatus(InfoBarSeverity.Error, "Cannot reach server", ErrorText.FormatError(ex));
        }
        finally
        {
            SetAuthBusy(false);
        }
    }

    /// <summary>Whether this is the starting password of an invitation, and not somebody's own.</summary>
    private static async Task<bool> IsInvitedAsync(string serverUrl, string password)
    {
        if (!OpsDesk.Drive.Ffi.DriveFfiMethods.LooksLikeStartingPassword(password))
        {
            return false;
        }
        try
        {
            await DriveVaultService.CheckStartingPasswordAsync(serverUrl, password);
            return true;
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            throw new InvalidOperationException(
                "This starting password was used already, or it ran out. Ask the person who invited you for a new one.");
        }
    }

    private async void OnAuthSubmitClick(object sender, RoutedEventArgs e) => await SignInAsync();

    /// <summary>Without the password: another device that is signed in says yes.</summary>
    private async void OnLinkSignInClick(object sender, RoutedEventArgs e)
    {
        var serverUrl = ServerAddress.WithTrust(AuthServerUrlBox.Text, _trustedServer);
        if (!DriveVaultService.CheckServerUrl(serverUrl).IsValid)
        {
            ServerPanel.Visibility = Visibility.Visible;
            SetAuthStatus(InfoBarSeverity.Warning, "Which server?", "Type the address of your server first, such as drive.example.com.");
            AuthServerUrlBox.Focus(FocusState.Programmatic);
            return;
        }
        SetAuthBusy(true);
        LinkedSignIn? linked = null;
        try
        {
            if (await ConfirmCertificateAsync(serverUrl) is not { } confirmed)
            {
                return;
            }
            linked = await new DeviceLinkDialog().SignInAsync(
                Content.XamlRoot, ServerAddress.Shown(confirmed), () => DriveVaultService.AskToSignInAsync(confirmed));
            if (linked is null)
            {
                return;
            }
            var signedIn = await _vault.UseLinkedSignInAsync(confirmed, linked);
            await CompleteSignInAsync(confirmed, signedIn, KeepSignedInCheckBox.IsChecked == true);
            AppEventLog.Current.LogSignInResult(SignInOutcome.Succeeded, SignInFlow.Password);
        }
        catch (Exception ex)
        {
            AppEventLog.Current.LogSignInResult(SignInOutcome.Failed, SignInFlow.Password);
            SetAuthStatus(InfoBarSeverity.Error, "Could not sign in", ErrorText.FormatError(ex));
            if (linked is not null && VaultView.Visibility == Visibility.Collapsed)
            {
                // Nothing is saved yet, and the code is used up, so this PC would only stay in the list of devices.
                // Not waited for, as that can take a minute without a connection.
                _ = _vault.SignOutAsync();
            }
        }
        finally
        {
            SetAuthBusy(false);
        }
    }

    private async Task SignInAsync()
    {
        var serverUrl = ServerAddress.WithTrust(AuthServerUrlBox.Text, _trustedServer);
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

        // Whoever only has a starting password chooses the username together with the password.
        var chooses = string.IsNullOrWhiteSpace(email) &&
            OpsDesk.Drive.Ffi.DriveFfiMethods.LooksLikeStartingPassword(password);
        if (string.IsNullOrWhiteSpace(email) && !chooses)
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Username missing", "Enter your username or email address.");
            return;
        }

        if (string.IsNullOrEmpty(password))
        {
            SetAuthStatus(InfoBarSeverity.Warning, "Password Required", "Enter your password.");
            return;
        }

        var firstTime = false;
        SetAuthBusy(true);
        try
        {
            if (await ConfirmCertificateAsync(serverUrl) is not { } confirmed)
            {
                return;
            }
            serverUrl = confirmed;
            SignedInResult? signedIn = null;
            var status = await DriveVaultService.CheckServerAuthStatusAsync(serverUrl);
            // Somebody who was invited joins in the same way as the admin did.
            // With a username it is somebody's own password, which the server must not learn.
            firstTime = !status.HasUsers || (chooses && await IsInvitedAsync(serverUrl, password));
            if (firstTime)
            {
                if (!status.HasUsers && !status.NeedsAdminLogin)
                {
                    SetAuthStatus(
                        InfoBarSeverity.Warning,
                        "This server has no account yet",
                        "It runs an older version. Run its setup line again, and sign in with the admin login that it shows.");
                    return;
                }
                await DriveVaultService.CheckStartingPasswordAsync(serverUrl, password);
                var dialog = chooses
                    ? new OwnPasswordDialog(new Uri(serverUrl).Authority, _suggestedName)
                    : new OwnPasswordDialog(email.ToLowerInvariant());
                if (!await dialog.AskAsync(Content.XamlRoot, async () =>
                {
                    if (chooses)
                    {
                        email = dialog.Username;
                    }
                    signedIn = await _vault.SetUpAccountAsync(serverUrl, email, password, dialog.Password);
                }))
                {
                    AppEventLog.Current.LogSignInResult(SignInOutcome.Canceled, SignInFlow.Register);
                    return;
                }
                password = dialog.Password;
                AuthPasswordBox.Password = string.Empty;
                _suggestedName = null;
            }
            else
            {
                TwoStepSignInResult begin;
                try
                {
                    begin = await _vault.BeginTwoStepSignInAsync(serverUrl, email, password);
                }
                catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex)
                    && OpsDesk.Drive.Ffi.DriveFfiMethods.LooksLikeStartingPassword(password))
                {
                    SetAuthStatus(
                        InfoBarSeverity.Error,
                        "Sign-in failed",
                        "Your username or password is incorrect. If this is a starting password, leave the username empty.");
                    return;
                }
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
                        AppEventLog.Current.LogSignInResult(SignInOutcome.Canceled, SignInFlow.Password);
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
            if (firstTime)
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
            AppEventLog.Current.LogSignInResult(
                SignInOutcome.Succeeded,
                firstTime ? SignInFlow.Register : SignInFlow.Password);
            if (recoveryKeyProblem is not null)
            {
                SetStatus(
                    InfoBarSeverity.Warning,
                    "Account created, but you have no recovery key",
                    $"{recoveryKeyProblem} Choose \"New recovery key\" in Settings: without one, a forgotten password cannot be reset.");
            }
            else if (firstTime)
            {
                SetStatus(InfoBarSeverity.Success, "Account created", "Your account is ready.");
            }
        }
        catch (Exception ex)
        {
            if (SafeExceptionInspector.IsOffline(ex))
            {
                AppEventLog.Current.LogOfflineDetected(OfflineOperation.Auth);
            }
            AppEventLog.Current.LogSignInResult(
                DriveVaultService.IsUnauthorized(ex) ? SignInOutcome.Unauthorized : SignInOutcome.Failed,
                firstTime ? SignInFlow.Register : SignInFlow.Password,
                ex);
            SetAuthStatus(
                InfoBarSeverity.Error,
                firstTime ? "The first sign-in did not work" : "Sign-in failed",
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
            AppEventLog.Current.LogActionFailed(AppAction.SyncCommand, ex);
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
            AppEventLog.Current.LogSettingChanged(SettingKey.Password);
            SetStatus(InfoBarSeverity.Success, "Password changed", "Your other devices were signed out.");
        }
    }

    private async void OnLostDeviceClick(object sender, RoutedEventArgs e)
    {
        var dialog = ChangePasswordDialog.ForLostDevice();
        if (await dialog.AskAsync(Content.XamlRoot, async () =>
        {
            var signedIn = await _vault.ReplaceKeysAsync(
                _settings.ServerUrl,
                _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
                _vault.SignedInEmail ?? _settings.Email,
                dialog.CurrentPassword,
                dialog.NewPassword);
            // Both still have the sign-in that has just ended.
            SharedFoldersPageControl.ResetSession();
            await TransfersPanelControl.StopAllAsync();
            await CompleteSignInAsync(_settings.ServerUrl, signedIn, _settings.KeepSignedIn);
        }))
        {
            AppEventLog.Current.LogSettingChanged(SettingKey.VaultKeys);
            SetStatus(InfoBarSeverity.Success, "The lost device is locked out", "Now make a new recovery key.");
            await MakeRecoveryKeyAsync();
        }
    }

    private async void OnDeleteAccountClick(object sender, RoutedEventArgs e)
    {
        if (_isBusy || ImportPageControl.IsBusy)
        {
            return;
        }

        var backups = false;
        try
        {
            backups = (await _vault.GetUsageAsync()).BackupsOn == true;
        }
        catch (Exception)
        {
            // Only decides whether one more line is shown.
        }
        var dialog = new DeleteAccountDialog(backups);
        if (await dialog.AskAsync(Content.XamlRoot, () => _vault.DeleteAccountAsync(
            _settings.ServerUrl,
            _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
            _vault.SignedInEmail ?? _settings.Email,
            dialog.CurrentPassword)))
        {
            await SignOutAsync("Account deleted", "Your account and everything in it are gone from the server.");
        }
    }

    private async void OnNewRecoveryKeyClick(object sender, RoutedEventArgs e) => await MakeRecoveryKeyAsync();

    private async Task MakeRecoveryKeyAsync()
    {
        var dialog = new NewRecoveryKeyDialog();
        var key = string.Empty;
        if (await dialog.AskAsync(Content.XamlRoot, async () => key = await _vault.CreateRecoveryKeyAsync(
            _settings.ServerUrl,
            _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
            _vault.SignedInEmail ?? _settings.Email,
            dialog.CurrentPassword)))
        {
            AppEventLog.Current.LogSettingChanged(SettingKey.RecoveryKey);
            // The old key no longer works, so this one must not be lost: Esc does not close it.
            await DialogForm.ShowAsync(new RecoveryKeyDialog(key, AppWindow.Id) { XamlRoot = Content.XamlRoot });
        }
    }

    private async void OnSaveProblemReportClick(object sender, RoutedEventArgs e)
    {
        var button = (Control)sender;
        button.IsEnabled = false;
        try
        {
            await ProblemReportDialog.ShowReportAsync(Content.XamlRoot, AppWindow.Id);
        }
        finally
        {
            button.IsEnabled = true;
        }
    }

    private async void OnSignOutClick(object sender, RoutedEventArgs e)
    {
        if (_isBusy || ImportPageControl.IsBusy)
        {
            return;
        }

        if (await AskAsync(
            "Sign out?",
            "Everything from your drive is removed from this PC, also from the Recycle Bin. It stays in your drive and on your other devices. " +
            "You need your password to sign in again.",
            "Sign out") is false)
        {
            return;
        }

        BeforeSignOut before;
        SetBusy(true, "Checking that everything is in your drive...");
        try
        {
            before = await ExplorerService.BeforeSignOutAsync();
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.SignOut, OfflineOperation.VaultRequest, ex);
            before = new(false, 0, []);
        }
        finally
        {
            SetBusy(false, null);
        }

        var everything = false;
        if (!before.IsKnown || before.OnlyHere > 0)
        {
            var (title, text) = SignOutText.Warning(before);
            everything = await AskAsync(title, text, "Delete and sign out");
            if (!everything)
            {
                return;
            }
        }
        await SignOutAsync("Signed out", "Nothing of your drive is left on this PC.", removes: true, everything);
    }

    /// <summary>Something that cannot be taken back. Cancel is the default.</summary>
    private async Task<bool> AskAsync(string title, string text, string yes) =>
        await DialogForm.ShowAsync(new ContentDialog
        {
            XamlRoot = Content.XamlRoot,
            Title = title,
            Content = new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = yes,
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
        }) == ContentDialogResult.Primary;

    /// <param name="removes">Whether the drive's files go from this PC. Not for a deleted account, as these are
    /// the last copies then.</param>
    private async Task SignOutAsync(string title, string message, bool removes = false, bool everything = false)
    {
        SetBusy(true, "Signing out...");
        try
        {
            string? explorerProblem = null;
            var left = new LeftOnThisPc([], 0);
            try
            {
                if (removes)
                {
                    left = await ExplorerService.SignOutAndRemoveAsync(everything);
                }
                else
                {
                    await ExplorerService.SignOutAsync();
                }
            }
            catch (Exception ex)
            {
                explorerProblem = ErrorText.FormatError(ex);
            }
            await TransfersPanelControl.StopAllAsync();
            _photoSearch.ForgetHere();
            _photoPreviews?.ForgetHere();
            await _vault.SignOutAsync();
            AppSettingsService.SetSavedSession(_settings, null);
            _settings.Email = string.Empty;
            AppSettingsService.Save(_settings);
            MainNavigation.SelectedItem = null;
            ShowSignInView();
            AccountText.Text = string.Empty;
            AuthEmailBox.Text = string.Empty;
            if (!left.IsNothing)
            {
                // Changed or opened by another program in the last moment.
                AppEventLog.Current.LogSignOutResult(SignOutOutcome.Partial);
                SetAuthStatus(InfoBarSeverity.Warning, title, SignOutText.Left(left));
            }
            else if (explorerProblem is null)
            {
                AppEventLog.Current.LogSignOutResult(SignOutOutcome.Succeeded);
                SetAuthStatus(InfoBarSeverity.Informational, title, message);
            }
            else
            {
                AppEventLog.Current.LogSignOutResult(SignOutOutcome.Partial);
                SetAuthStatus(
                    InfoBarSeverity.Warning,
                    $"{title}, but files may be left",
                    "Look for the folders OpsDesk Drive and OpsDesk Drive Shared in your user folder, and delete what is " +
                    "still there from this account. That does not touch your drive. " + explorerProblem);
            }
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
        LinkSignInButton.IsEnabled = !busy;
        ForgotPasswordButton.IsEnabled = !busy;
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
