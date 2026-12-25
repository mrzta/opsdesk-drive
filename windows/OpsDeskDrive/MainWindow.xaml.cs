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
        ServerUrlBox.Text = _settings.ServerUrl;
        OnboardingServerUrlBox.Text = _settings.ServerUrl;

        FilesListView.ItemsSource = _items;
        Closed += (_, _) => _vault.Dispose();

        if (forceOnboardingForSmokeTest || !_settings.OnboardingCompleted)
        {
            ShowOnboarding(step: 1);
        }
        else
        {
            ShowVaultView();
        }
    }

    public void VerifyUiReadyForSmokeTest()
    {
        if (OnboardingView is null || VaultView is null || FilesListView is null)
        {
            throw new InvalidOperationException("MainWindow XAML tree failed to initialize.");
        }

        if (OnboardingView.Visibility != Visibility.Visible)
        {
            throw new InvalidOperationException("Expected first-run onboarding view to be visible.");
        }

        // Fails here, not on the user's first upload, if the pickers are missing from the package.
        _ = CreateUploadPicker();
        _ = CreateSavePicker("smoke-test.txt");
    }

    // -------------------------------------------------------------------------
    // Onboarding Wizard
    // -------------------------------------------------------------------------

    private void ShowOnboarding(int step)
    {
        OnboardingView.Visibility = Visibility.Visible;
        VaultView.Visibility = Visibility.Collapsed;
        SetOnboardingStep(step);
    }

    private void ShowVaultView()
    {
        OnboardingView.Visibility = Visibility.Collapsed;
        VaultView.Visibility = Visibility.Visible;
    }

    private void SetOnboardingStep(int step)
    {
        OnboardingStep1.Visibility = step == 1 ? Visibility.Visible : Visibility.Collapsed;
        OnboardingStep2.Visibility = step == 2 ? Visibility.Visible : Visibility.Collapsed;
        OnboardingStep3.Visibility = step == 3 ? Visibility.Visible : Visibility.Collapsed;
        OnboardingStatusBar.IsOpen = false;

        ApplyStepBadgeStyle(Step1Badge, Step1BadgeText, active: step == 1);
        ApplyStepBadgeStyle(Step2Badge, Step2BadgeText, active: step == 2);
        ApplyStepBadgeStyle(Step3Badge, Step3BadgeText, active: step == 3);
    }

    private void ApplyStepBadgeStyle(Border badge, TextBlock label, bool active)
    {
        var bgKey = active ? "AccentFillColorDefaultBrush" : "CardStrokeColorDefaultBrush";
        if (Application.Current.Resources.TryGetValue(bgKey, out var bg) && bg is Brush bgBrush)
        {
            badge.Background = bgBrush;
        }

        var fgKey = active ? "TextOnAccentFillColorPrimaryBrush" : "TextFillColorPrimaryBrush";
        if (Application.Current.Resources.TryGetValue(fgKey, out var fg) && fg is Brush fgBrush)
        {
            label.Foreground = fgBrush;
        }
    }

    private void OnOpenOnboardingClick(object sender, RoutedEventArgs e)
    {
        OnboardingServerUrlBox.Text = string.IsNullOrWhiteSpace(ServerUrlBox.Text)
            ? _settings.ServerUrl
            : ServerUrlBox.Text.Trim();
        if (!string.IsNullOrWhiteSpace(ApiTokenBox.Password))
        {
            OnboardingApiTokenBox.Password = ApiTokenBox.Password;
        }
        ShowOnboarding(step: 1);
    }

    private void OnOnboardingSkipClick(object sender, RoutedEventArgs e)
    {
        _settings.OnboardingCompleted = true;
        AppSettingsService.Save(_settings);
        ShowVaultView();
    }

    private void OnOnboardingStep1NextClick(object sender, RoutedEventArgs e)
    {
        SetOnboardingStep(2);
    }

    private void OnOnboardingStep2BackClick(object sender, RoutedEventArgs e)
    {
        SetOnboardingStep(1);
    }

    private async void OnOnboardingTestConnectionClick(object sender, RoutedEventArgs e)
    {
        SetOnboardingBusy(true);
        try
        {
            var (ok, message) = await DriveVaultService.TestServerHealthAsync(OnboardingServerUrlBox.Text);
            SetOnboardingStatus(
                ok ? InfoBarSeverity.Success : InfoBarSeverity.Error,
                ok ? "Server reachable" : "Connection failed",
                message);
        }
        finally
        {
            SetOnboardingBusy(false);
        }
    }

    private void OnOnboardingStep2NextClick(object sender, RoutedEventArgs e)
    {
        var serverUrl = (OnboardingServerUrlBox.Text ?? string.Empty).Trim();
        if (!Uri.TryCreate(serverUrl, UriKind.Absolute, out var uri) ||
            (uri.Scheme != Uri.UriSchemeHttp && uri.Scheme != Uri.UriSchemeHttps))
        {
            SetOnboardingStatus(InfoBarSeverity.Warning, "Invalid Server URL", "Enter a valid http:// or https:// URL.");
            return;
        }

        if (string.IsNullOrWhiteSpace(OnboardingApiTokenBox.Password))
        {
            SetOnboardingStatus(InfoBarSeverity.Warning, "API Token Required", "Enter the server's API_TOKEN to authenticate requests.");
            return;
        }

        SetOnboardingStep(3);
    }

    private void OnOnboardingStep3BackClick(object sender, RoutedEventArgs e)
    {
        SetOnboardingStep(2);
    }

    private void OnOnboardingModeChanged(object sender, RoutedEventArgs e)
    {
        if (OnboardingConfirmPasswordPanel is null || OnboardingFinishButton is null)
        {
            return;
        }

        var creating = OnboardingModeCreateRadio.IsChecked == true;
        OnboardingConfirmPasswordPanel.Visibility = creating ? Visibility.Visible : Visibility.Collapsed;
        OnboardingFinishButton.Content = creating ? "Create Keystore & Open Vault" : "Unlock & Open Vault";
    }

    private async void OnOnboardingFinishClick(object sender, RoutedEventArgs e)
    {
        var serverUrl = (OnboardingServerUrlBox.Text ?? string.Empty).Trim();
        var apiToken = OnboardingApiTokenBox.Password ?? string.Empty;
        var password = OnboardingPasswordBox.Password ?? string.Empty;
        var createNew = OnboardingModeCreateRadio.IsChecked == true;

        if (string.IsNullOrWhiteSpace(password))
        {
            SetOnboardingStatus(InfoBarSeverity.Warning, "Vault Password Required", "Enter your Argon2id vault passphrase.");
            return;
        }

        if (createNew)
        {
            if (password.Length < 8)
            {
                SetOnboardingStatus(InfoBarSeverity.Warning, "Weak Password", "Choose a passphrase of at least 8 characters.");
                return;
            }

            if (!string.Equals(password, OnboardingConfirmPasswordBox.Password, StringComparison.Ordinal))
            {
                SetOnboardingStatus(InfoBarSeverity.Warning, "Passwords Do Not Match", "Re-enter the same vault passphrase in both fields.");
                return;
            }
        }

        SetOnboardingBusy(true);
        try
        {
            var suite = _vault.Connect(serverUrl, apiToken, password);
            CipherSuiteText.Text = $"Cipher Suite: {suite}";

            if (createNew)
            {
                await _vault.InitKeystoreAsync(force: false);
            }

            await LoadNodesInternalAsync();

            _settings.ServerUrl = serverUrl;
            _settings.OnboardingCompleted = true;
            AppSettingsService.Save(_settings);

            ServerUrlBox.Text = serverUrl;
            ApiTokenBox.Password = apiToken;
            PasswordBox.Password = password;

            ShowVaultView();
            SetStatus(
                InfoBarSeverity.Success,
                createNew ? "Vault created & unlocked" : "Vault unlocked",
                createNew
                    ? "Initialized post-quantum ML-KEM-1024 + X25519 keystore and opened vault."
                    : $"Loaded {_items.Count} decrypted node(s).");
        }
        catch (Exception ex) when (createNew && DriveVaultService.IsKeystoreAlreadyExists(ex))
        {
            SetOnboardingStatus(
                InfoBarSeverity.Warning,
                "Vault Already Exists",
                "A keystore already exists on this server. Switch to 'Unlock existing vault' to sign in.");
        }
        catch (Exception ex)
        {
            SetOnboardingStatus(
                InfoBarSeverity.Error,
                createNew ? "Vault setup failed" : "Could not unlock vault",
                DriveVaultService.FormatError(ex));
        }
        finally
        {
            SetOnboardingBusy(false);
            UpdateActionButtons();
        }
    }

    private void SetOnboardingBusy(bool busy)
    {
        OnboardingBusyRing.IsActive = busy;
        OnboardingBusyRing.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
        OnboardingTestConnButton.IsEnabled = !busy;
        OnboardingFinishButton.IsEnabled = !busy;
    }

    private void SetOnboardingStatus(InfoBarSeverity severity, string title, string message)
    {
        OnboardingStatusBar.Severity = severity;
        OnboardingStatusBar.Title = title;
        OnboardingStatusBar.Message = message;
        OnboardingStatusBar.IsOpen = true;
    }

    // -------------------------------------------------------------------------
    // Main Vault Actions
    // -------------------------------------------------------------------------

    private async void OnConnectAndRefreshClick(object sender, RoutedEventArgs e)
    {
        if (!TryConnectFromInputs())
        {
            return;
        }

        await RefreshFilesAsync();
    }

    private async void OnInitKeystoreClick(object sender, RoutedEventArgs e)
    {
        if (!TryConnectFromInputs())
        {
            return;
        }

        await RunBusyAsync("Initializing post-quantum keystore...", async () =>
        {
            try
            {
                await _vault.InitKeystoreAsync(force: false);
                SetStatus(InfoBarSeverity.Success, "Keystore initialized", "Created ML-KEM-1024 + X25519 + Argon2id keystore on server.");
            }
            catch (Exception ex) when (DriveVaultService.IsKeystoreAlreadyExists(ex))
            {
                var confirm = new ContentDialog
                {
                    Title = "Keystore Already Exists",
                    Content = "A keystore already exists on this server. Overwriting it will make previously encrypted files undecryptable unless you backed up the old key. Overwrite anyway?",
                    PrimaryButtonText = "Overwrite",
                    CloseButtonText = "Cancel",
                    DefaultButton = ContentDialogButton.Close,
                    XamlRoot = Content.XamlRoot,
                };

                if (await confirm.ShowAsync() == ContentDialogResult.Primary)
                {
                    await _vault.InitKeystoreAsync(force: true);
                    SetStatus(InfoBarSeverity.Success, "Keystore overwritten", "Initialized a fresh post-quantum keystore.");
                }
                else
                {
                    SetStatus(InfoBarSeverity.Informational, "Cancelled", "Existing keystore was preserved.");
                }
            }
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
        if (!_vault.IsConnected && !TryConnectFromInputs())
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
                mimeType: string.Empty, // drive_ffi derives it from the file extension
                parentId: null,
                resume: resume);

            SetStatus(
                InfoBarSeverity.Success,
                $"Uploaded {fileName}",
                $"node={res.NodeId} | chunks={res.ChunkCount} (skipped {res.ResumedSkippedChunks}) | blake3={res.Blake3Hash[..16]}...");

            await LoadNodesInternalAsync();
        });
    }

    private async void OnDownloadClick(object sender, RoutedEventArgs e)
    {
        if (FilesListView.SelectedItem is not DriveItemViewModel selected || selected.IsDir)
        {
            return;
        }

        var dest = await PickPathAsync(async () => (await CreateSavePicker(selected.Name).PickSaveFileAsync())?.Path);
        if (dest is null)
        {
            return;
        }

        await RunBusyAsync($"Downloading and verifying '{selected.Name}'...", async () =>
        {
            await _vault.DownloadFileAsync(selected.NodeId, dest);
            SetStatus(
                InfoBarSeverity.Success,
                $"Downloaded {selected.Name}",
                $"Decrypted and BLAKE3-verified -> {dest}");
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
            Title = "Delete Node",
            Content = $"Soft-delete '{selected.Path}' ({selected.NodeId})? A DELETE sync event will be appended and orphaned blobs will be reclaimed after the server GC grace period.",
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
            SetStatus(InfoBarSeverity.Success, "Deleted", $"Soft-deleted {selected.Path}");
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
        await RunBusyAsync("Fetching delta sync log...", async () =>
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
            Title = $"Delta Sync Log ({events.Count} events)",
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

    private bool TryConnectFromInputs()
    {
        try
        {
            var serverUrl = (ServerUrlBox.Text ?? string.Empty).Trim();
            var suite = _vault.Connect(serverUrl, ApiTokenBox.Password, PasswordBox.Password);
            CipherSuiteText.Text = $"Cipher Suite: {suite}";

            if (!string.Equals(_settings.ServerUrl, serverUrl, StringComparison.Ordinal))
            {
                _settings.ServerUrl = serverUrl;
                AppSettingsService.Save(_settings);
            }

            UpdateActionButtons();
            return true;
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Connection failed", DriveVaultService.FormatError(ex));
            return false;
        }
    }

    private Task RefreshFilesAsync() =>
        RunBusyAsync("Unlocking vault and decrypting file list...", async () =>
        {
            await LoadNodesInternalAsync();
            SetStatus(InfoBarSeverity.Success, "Vault unlocked", $"Loaded {_items.Count} decrypted node(s).");
        });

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
        ConnectButton.IsEnabled = !busy;
        InitKeyButton.IsEnabled = !busy;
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
}
