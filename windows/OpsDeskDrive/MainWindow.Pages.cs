using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;

namespace OpsDeskDrive;

/// <summary>What the rows of the Settings page open.</summary>
public sealed partial class MainWindow
{
    private void OnImportClick(object sender, RoutedEventArgs e) => ShowPage("Import");


    private async void OnTwoStepActionClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected)
        {
            return;
        }

        try
        {
            var status = await _vault.GetTwoStepStatusAsync(
                _settings.ServerUrl,
                _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."));
            if (status.Enabled)
            {
                await DisableTwoStepAsync();
            }
            else
            {
                await SetupTwoStepAsync();
            }
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Could not manage two-step sign-in", DriveVaultService.FormatError(ex));
        }
    }

    private async Task DisableTwoStepAsync()
    {
        var password = new PasswordBox { Header = "Current password" };
        var code = new TextBox { Header = "Authenticator or backup code" };
        var panel = new StackPanel { Spacing = 12, MinWidth = 420 };
        panel.Children.Add(password);
        panel.Children.Add(code);
        var dialog = new ContentDialog
        {
            Title = "Turn off two-step sign-in",
            Content = panel,
            PrimaryButtonText = "Turn off",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };
        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary ||
            string.IsNullOrEmpty(password.Password) ||
            string.IsNullOrWhiteSpace(code.Text))
        {
            return;
        }

        await RunBusyAsync("Turning off two-step sign-in", async () =>
        {
            await _vault.DisableTwoStepAsync(
                _settings.ServerUrl,
                _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
                _vault.SignedInEmail ?? _settings.Email,
                password.Password,
                code.Text.Trim());
            AppEventLog.Current.LogSettingChanged(SettingKey.TwoStepAuth);
            await RefreshTwoStepStatusAsync();
            SetStatus(InfoBarSeverity.Success, "Two-step sign-in turned off", "You can turn it on again from Settings.");
        });
    }

    private async Task SetupTwoStepAsync()
    {
        var password = new PasswordBox { Header = "Current password" };
        var passwordPanel = new StackPanel { Spacing = 12, MinWidth = 420 };
        passwordPanel.Children.Add(password);
        var passwordDialog = new ContentDialog
        {
            Title = "Set up two-step sign-in",
            Content = passwordPanel,
            PrimaryButtonText = "Continue",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };
        if (await DialogForm.ShowAsync(passwordDialog) != ContentDialogResult.Primary ||
            string.IsNullOrEmpty(password.Password))
        {
            return;
        }

        var setup = await _vault.StartTwoStepSetupAsync(
            _settings.ServerUrl,
            _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
            _vault.SignedInEmail ?? _settings.Email,
            password.Password);

        var code = new TextBox { Header = "Code from the authenticator app", PlaceholderText = "123456" };
        var uri = new TextBlock
        {
            Text = setup.OtpauthUri,
            TextWrapping = TextWrapping.Wrap,
            IsTextSelectionEnabled = true,
            FontFamily = new Microsoft.UI.Xaml.Media.FontFamily("Consolas"),
            FontSize = 12,
        };
        var setupPanel = new StackPanel { Spacing = 12, MinWidth = 420 };
        if (QrCodeView.For(setup.OtpauthUri, 200, "QR code for your authenticator app") is { } qr)
        {
            setupPanel.Children.Add(new TextBlock
            {
                Text = "Scan this with the authenticator app on your phone:",
                TextWrapping = TextWrapping.Wrap,
            });
            setupPanel.Children.Add(qr);
        }
        setupPanel.Children.Add(new TextBlock
        {
            Text = "Or add this setup key or URI to your authenticator app:",
            TextWrapping = TextWrapping.Wrap,
        });
        setupPanel.Children.Add(new TextBox
        {
            Header = "Setup key",
            Text = setup.SecretBase32,
            IsReadOnly = true,
        });
        setupPanel.Children.Add(uri);
        setupPanel.Children.Add(code);

        var setupDialog = new ContentDialog
        {
            Title = "Scan or enter the setup key",
            Content = setupPanel,
            PrimaryButtonText = "Confirm",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };
        if (await DialogForm.ShowAsync(setupDialog) != ContentDialogResult.Primary ||
            string.IsNullOrWhiteSpace(code.Text))
        {
            return;
        }

        var codes = await _vault.ConfirmTwoStepSetupAsync(
            _settings.ServerUrl,
            _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."),
            code.Text.Trim());

        var backupText = new TextBlock
        {
            Text = string.Join(Environment.NewLine, codes),
            TextWrapping = TextWrapping.Wrap,
            IsTextSelectionEnabled = true,
        };
        var backupDialog = new ContentDialog
        {
            Title = "Save your backup codes",
            Content = backupText,
            PrimaryButtonText = "Saved",
            CloseButtonText = "Close",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };
        // These codes are only shown once, so wait for any other dialog.
        while (DialogForm.IsOpen)
        {
            await Task.Delay(200);
        }
        await DialogForm.ShowAsync(backupDialog);
        AppEventLog.Current.LogSettingChanged(SettingKey.TwoStepAuth);
        await RefreshTwoStepStatusAsync();
        SetStatus(InfoBarSeverity.Success, "Two-step sign-in turned on", "Save these backup codes somewhere safe.");
    }

    public async Task RefreshTwoStepStatusAsync()
    {
        if (!_vault.IsConnected)
        {
            return;
        }
        try
        {
            var status = await _vault.GetTwoStepStatusAsync(
                _settings.ServerUrl,
                _vault.SessionToken ?? throw new InvalidOperationException("No active session is available."));
            TwoStepStatusText.Text = status.Enabled
                ? $"On - {status.BackupCodesRemaining} backup codes remaining"
                : "Off";
            TwoStepActionButton.Content = status.Enabled ? "Turn off" : "Set up";
        }
        catch
        {
            TwoStepStatusText.Text = "Unavailable";
            TwoStepActionButton.Content = "Retry";
        }
    }

    private async void OnChooseFoldersClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected)
        {
            return;
        }

        IReadOnlyList<DriveItemViewModel> folders;
        HashSet<string> hidden;
        try
        {
            var nodes = await _vault.ListNodesAsync();
            folders = nodes.Where(item => item.IsDir).ToList();
            hidden = await ExplorerService.GetHiddenFoldersAsync();
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Could not load folders", ErrorText.FormatError(ex));
            return;
        }

        var dialog = new ChooseFoldersDialog(folders, hidden)
        {
            XamlRoot = Content.XamlRoot,
        };
        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync("Updating folders", async () =>
        {
            await ExplorerService.SetHiddenFoldersAsync(dialog.HiddenFolderIds);
            AppEventLog.Current.LogSettingChanged(SettingKey.HiddenFolders);
            SetStatus(
                InfoBarSeverity.Success,
                "Folders updated",
                "The File Explorer folder will catch up in a moment.");
        });
    }

    private async void OnOpenSpeedSettingsClick(object sender, RoutedEventArgs e)
    {
        const double bytesPerKilobyte = 1024.0;
        const double maxKilobytesPerSecond = 10_000_000;

        var uploadBox = new NumberBox
        {
            Header = "Maximum upload speed (KB/s, 0 means no limit)",
            Minimum = 0,
            Maximum = maxKilobytesPerSecond,
            Value = _settings.MaxUploadBytesPerSecond / bytesPerKilobyte,
            SmallChange = 64,
        };
        AutomationProperties.SetName(uploadBox, "Maximum upload speed");
        var downloadBox = new NumberBox
        {
            Header = "Maximum download speed (KB/s, 0 means no limit)",
            Minimum = 0,
            Maximum = maxKilobytesPerSecond,
            Value = _settings.MaxDownloadBytesPerSecond / bytesPerKilobyte,
            SmallChange = 64,
        };
        AutomationProperties.SetName(downloadBox, "Maximum download speed");
        var meteredToggle = new ToggleSwitch
        {
            Header = "Pause syncing on metered connections",
            OnContent = "On",
            OffContent = "Off",
            IsOn = _settings.PauseOnMeteredConnections,
        };
        AutomationProperties.SetName(meteredToggle, "Pause syncing on metered connections");
        var batteryToggle = new ToggleSwitch
        {
            Header = "Pause syncing on battery saver",
            OnContent = "On",
            OffContent = "Off",
            IsOn = _settings.PauseOnBatterySaver,
        };
        AutomationProperties.SetName(batteryToggle, "Pause syncing on battery saver");
        var note = new TextBlock
        {
            Text = "Opening a file by hand still downloads it while syncing is paused.",
            TextWrapping = TextWrapping.Wrap,
            FontSize = 12,
        };

        var panel = new StackPanel { Spacing = 12, MinWidth = 420 };
        panel.Children.Add(uploadBox);
        panel.Children.Add(downloadBox);
        panel.Children.Add(meteredToggle);
        panel.Children.Add(batteryToggle);
        panel.Children.Add(note);

        var dialog = new ContentDialog
        {
            Title = "Speed and battery",
            Content = panel,
            PrimaryButtonText = "Save",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };

        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary)
        {
            return;
        }

        var upload = uploadBox.Value;
        var download = downloadBox.Value;
        if (double.IsNaN(upload) || double.IsNaN(download) ||
            upload < 0 || download < 0 || upload > maxKilobytesPerSecond ||
            download > maxKilobytesPerSecond)
        {
            SetStatus(
                InfoBarSeverity.Warning,
                "Invalid speed limit",
                "Enter 0 or a number of KB/s between 0 and 10,000,000.");
            return;
        }

        _settings.MaxUploadBytesPerSecond = checked((long)Math.Round(upload * bytesPerKilobyte));
        _settings.MaxDownloadBytesPerSecond = checked((long)Math.Round(download * bytesPerKilobyte));
        _settings.PauseOnMeteredConnections = meteredToggle.IsOn;
        _settings.PauseOnBatterySaver = batteryToggle.IsOn;
        AppSettingsService.Save(_settings);
        AppEventLog.Current.LogSettingChanged(SettingKey.SpeedAndBattery);

        if (SyncStatusService.IsRunning())
        {
            try
            {
                await SyncStatusService.SendAsync("sync-now");
            }
            catch
            {
                // The background folder picks the new settings up on its next check anyway.
            }
        }
        SetStatus(InfoBarSeverity.Success, "Settings saved", "The new speed and pause settings are active.");
    }

    private async void OnOpenFreeSpaceSettingsClick(object sender, RoutedEventArgs e)
    {
        const double bytesPerGigabyte = 1024.0 * 1024.0 * 1024.0;
        const double maxGigabytes = 100_000;

        var enableToggle = new ToggleSwitch
        {
            Header = "Free up space automatically",
            OnContent = "On",
            OffContent = "Off",
            IsOn = _settings.FreeUpSpace,
        };
        AutomationProperties.SetName(enableToggle, "Free up space automatically");

        var ageBox = new ComboBox
        {
            Header = "Make files online-only when not opened for",
            ItemsSource = new[] { "14 days", "30 days", "60 days" },
            SelectedIndex = _settings.FreeUpSpaceAfterDays switch
            {
                14 => 0,
                60 => 2,
                _ => 1,
            },
            HorizontalAlignment = HorizontalAlignment.Stretch,
        };
        AutomationProperties.SetName(ageBox, "Days without opening");

        var lowSpaceBox = new NumberBox
        {
            Header = "Always free up space when less than this much disk space is free (GB, 0 turns this off)",
            Minimum = 0,
            Maximum = maxGigabytes,
            Value = _settings.FreeUpSpaceBelowFreeBytes / bytesPerGigabyte,
            SmallChange = 1,
        };
        AutomationProperties.SetName(lowSpaceBox, "Minimum free disk space in GB");

        var note = new TextBlock
        {
            Text = "Only files that are fully uploaded and unchanged are made online-only. Files marked \"Always keep on this device\" are never changed. Opening a file downloads it again.",
            TextWrapping = TextWrapping.Wrap,
            FontSize = 12,
        };

        var panel = new StackPanel { Spacing = 12, MinWidth = 420 };
        panel.Children.Add(enableToggle);
        panel.Children.Add(ageBox);
        panel.Children.Add(lowSpaceBox);
        panel.Children.Add(note);

        var dialog = new ContentDialog
        {
            Title = "Free up space",
            Content = panel,
            PrimaryButtonText = "Save",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };

        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary)
        {
            return;
        }

        var gigabytes = lowSpaceBox.Value;
        if (double.IsNaN(gigabytes) || gigabytes < 0 || gigabytes > maxGigabytes)
        {
            SetStatus(
                InfoBarSeverity.Warning,
                "Invalid free space amount",
                "Enter 0 or a number of GB between 0 and 100,000.");
            return;
        }

        _settings.FreeUpSpace = enableToggle.IsOn;
        _settings.FreeUpSpaceAfterDays = ageBox.SelectedIndex switch
        {
            0 => 14,
            2 => 60,
            _ => 30,
        };
        _settings.FreeUpSpaceBelowFreeBytes = checked((long)Math.Round(gigabytes * bytesPerGigabyte));
        AppSettingsService.Save(_settings);
        AppEventLog.Current.LogSettingChanged(SettingKey.FreeUpSpace);

        if (SyncStatusService.IsRunning())
        {
            try
            {
                await SyncStatusService.SendAsync("sync-now");
            }
            catch
            {
                // The background folder picks the new settings up on its next check anyway.
            }
        }
        SetStatus(InfoBarSeverity.Success, "Settings saved", "Files will be made online-only as needed.");
    }
}
