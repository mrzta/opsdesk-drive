using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;

namespace OpsDeskDrive;

public sealed partial class MainWindow
{
    /// <summary>Makes a shared folder of the selected one.</summary>
    private async void OnSharePeopleClick(object sender, RoutedEventArgs e)
    {
        if (Selected is not [{ IsDir: true } folder] || !_vault.IsConnected || await ShareWithPeopleAsync(folder) is not { } id)
        {
            return;
        }
        await RunBusyAsync("Refreshing", LoadNodesInternalAsync);
        MainNavigation.SelectedItem = SharedFoldersNavItem;
        await SharedFoldersPageControl.OpenNewAsync(id);
    }

    /// <returns>The id of the shared folder, or null if there is none.</returns>
    private async Task<string?> ShareWithPeopleAsync(DriveItemViewModel folder)
    {
        using var stop = new CancellationTokenSource();
        string? shared = null;
        var (running, signedOut) = (false, false);
        var bar = new ProgressBar { Visibility = Visibility.Collapsed };
        AutomationProperties.SetName(bar, "Sharing the folder");
        var problem = new InfoBar { IsClosable = false, Severity = InfoBarSeverity.Error };
        var dialog = new ContentDialog
        {
            Title = $"Share \"{folder.Name}\" with people?",
            Content = new StackPanel
            {
                Spacing = 16,
                MaxWidth = 480,
                Children = { new TextBlock { Text = SharedFolders.WhatSharingDoes(folder.Name), TextWrapping = TextWrapping.Wrap }, bar, problem },
            },
            PrimaryButtonText = "Share",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };
        var progress = new TransferProgressWatch(
            (done, total) => DispatcherQueue.TryEnqueue(() =>
            {
                bar.IsIndeterminate = total == 0 || done >= total;
                bar.Value = total == 0 ? 0 : 100.0 * done / total;
            }),
            stop.Token);

        dialog.PrimaryButtonClick += async (_, args) =>
        {
            args.Cancel = true;
            if (running)
            {
                return;
            }
            running = true;
            dialog.IsPrimaryButtonEnabled = false;
            problem.IsOpen = false;
            bar.IsIndeterminate = true;
            bar.Visibility = Visibility.Visible;
            try
            {
                shared = await _vault.ShareExistingFolderAsync(folder.NodeId, progress);
            }
            catch (DriveException.Cancelled)
            {
                // Nothing happened, as was asked for.
            }
            catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
            {
                signedOut = true;
            }
            catch (Exception ex)
            {
                AppEventLog.LogActionErrorOrOffline(AppAction.Other, OfflineOperation.VaultRequest, ex);
                problem.Message = ErrorText.FormatError(ex);
                problem.IsOpen = true;
            }
            running = false;
            bar.Visibility = Visibility.Collapsed;
            dialog.IsPrimaryButtonEnabled = true;
            if (shared is not null || signedOut || stop.IsCancellationRequested)
            {
                dialog.Hide();
            }
        };
        dialog.Closing += (_, args) =>
        {
            if (running)
            {
                // It closes once it has stopped, or is done after all.
                args.Cancel = true;
                stop.Cancel();
            }
        };
        await DialogForm.ShowAsync(dialog);
        if (signedOut)
        {
            OnSessionEnded();
        }
        return shared;
    }
}
