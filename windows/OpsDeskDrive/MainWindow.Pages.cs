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

    private void OnConflictsClick(object sender, RoutedEventArgs e) => ShowPage("Conflicts");

    private void OnServerUrlTextChanged(object sender, TextChangedEventArgs e)
    {
        var server = AuthServerUrlBox.Text.Trim();
        var check = server.Length > 0 ? DriveVaultService.CheckServerUrl(server) : null;
        InsecureServerWarning.IsOpen = check is { IsValid: true, UsesInsecureHttp: true };
        InsecureServerWarning.Message =
            "Your files stay encrypted, but others on this network can see and disturb the connection. "
            + "Only use http:// at home.";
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
}
