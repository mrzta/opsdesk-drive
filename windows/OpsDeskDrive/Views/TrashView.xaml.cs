using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record TrashItemViewModel(
    string NodeId,
    string Name,
    bool IsDir,
    ulong SizeBytes,
    long ExpiresAtUnix)
{
    public string IconGlyph => IsDir ? "\uE8D5" : "\uE8A5";

    public string FormattedSize => IsDir ? "-" : PresentationFormat.FormatBytes(SizeBytes);

    public string DaysLeft
    {
        get
        {
            return PresentationFormat.FormatDaysLeft(
                ExpiresAtUnix,
                DateTimeOffset.UtcNow.ToUnixTimeSeconds());
        }
    }
}

public sealed partial class TrashView : UserControl
{
    private readonly ObservableCollection<TrashItemViewModel> _items = new();
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _isBusy;

    public TrashView()
    {
        InitializeComponent();
        TrashListView.ItemsSource = _items;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public async Task RefreshAsync()
    {
        if (_vault is null)
        {
            return;
        }

        await RunBusyAsync("Loading trash...", async () =>
        {
            await LoadItemsAsync();
        });
    }

    private async Task LoadItemsAsync()
    {
        if (_vault is null)
        {
            return;
        }

        var items = await _vault.ListTrashAsync();
        _items.Clear();
        // What is in a folder comes back with it, so only the folder is shown.
        var ids = items.Select(item => item.NodeId).ToHashSet();
        foreach (var item in items.Where(item => item.ParentId is null || !ids.Contains(item.ParentId)))
        {
            _items.Add(new TrashItemViewModel(
                item.NodeId,
                item.Name,
                item.IsDir,
                item.SizeBytes,
                item.ExpiresAt));
        }
        EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        UpdateButtons();
    }

    private void OnTrashSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        UpdateButtons();
    }

    private async void OnRestoreClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || TrashListView.SelectedItem is not TrashItemViewModel selected)
        {
            return;
        }

        var includeContents = false;
        var confirm = new ContentDialog
        {
            Title = "Restore item",
            CloseButtonText = "Cancel",
            PrimaryButtonText = "Restore",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = XamlRoot,
        };

        if (selected.IsDir)
        {
            var choice = new CheckBox
            {
                Content = "Include everything inside this folder",
                Name = "IncludeContentsCheckBox",
                IsChecked = true,
            };
            AutomationProperties.SetName(choice, "Include everything inside this folder");
            confirm.Content = new StackPanel
            {
                Spacing = 12,
                Children =
                {
                    new TextBlock
                    {
                        Text = $"Restore '{selected.Name}'?",
                        TextWrapping = TextWrapping.Wrap,
                    },
                    choice,
                },
            };
            if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
            {
                return;
            }
            includeContents = choice.IsChecked == true;
        }
        else if (await ConfirmWithText(confirm, $"Restore '{selected.Name}'?") != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync($"Restoring '{selected.Name}'...", async () =>
        {
            var result = await _vault.RestoreFromTrashAsync(selected.NodeId, includeContents);
            AppEventLog.Current.LogItemRestored(RestoreSource.Trash, 1);
            SetStatus(
                result.Incomplete.Length == 0 ? InfoBarSeverity.Success : InfoBarSeverity.Warning,
                "Restore complete",
                result.Incomplete.Length == 0
                    ? $"Restored {selected.Name}."
                    : $"Restored {selected.Name}, but some contents could not be restored.");
            await LoadItemsAsync();
        });
    }

    private async Task<ContentDialogResult> ConfirmWithText(ContentDialog dialog, string text)
    {
        dialog.Content = new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap };
        return await DialogForm.ShowAsync(dialog);
    }

    private async void OnDeleteForeverClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || TrashListView.SelectedItem is not TrashItemViewModel selected)
        {
            return;
        }

        var confirm = new ContentDialog
        {
            Title = "Delete forever",
            Content = $"Permanently delete '{selected.Name}'"
                + (selected.IsDir ? " and everything inside it?" : "?")
                + " This cannot be undone.",
            PrimaryButtonText = "Delete forever",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
        };

        if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync($"Permanently deleting '{selected.Name}'...", async () =>
        {
            var count = await _vault.DeleteForeverAsync(selected.NodeId);
            AppEventLog.Current.LogItemDeleted(DeleteKind.Permanent, (int)Math.Min(count, int.MaxValue));
            SetStatus(
                InfoBarSeverity.Success,
                "Deleted forever",
                $"Permanently deleted {count} item(s).");
            await LoadItemsAsync();
        });
    }

    private async void OnEmptyTrashClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || _items.Count == 0)
        {
            return;
        }

        var confirm = new ContentDialog
        {
            Title = "Empty the trash?",
            Content = "Everything in the trash will be deleted for good. This cannot be undone.",
            PrimaryButtonText = "Empty trash",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
        };
        if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync("Emptying the trash...", async () =>
        {
            var count = await _vault.EmptyTrashAsync();
            AppEventLog.Current.LogItemDeleted(DeleteKind.Permanent, (int)Math.Min(count, int.MaxValue));
            await LoadItemsAsync();
            // A folder stays while something in it is not in the trash.
            SetStatus(
                _items.Count == 0 ? InfoBarSeverity.Success : InfoBarSeverity.Warning,
                "Deleted forever",
                _items.Count == 0
                    ? $"Permanently deleted {count} item(s)."
                    : $"Permanently deleted {count} item(s). What is left still holds files that are not in the trash.");
        });
    }

    private async Task RunBusyAsync(string message, Func<Task> action)
    {
        if (_isBusy)
        {
            return;
        }

        _isBusy = true;
        BusyRing.IsActive = true;
        BusyRing.Visibility = Visibility.Visible;
        UpdateButtons();

        try
        {
            await action();
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
                return;
            }
            AppEventLog.LogActionErrorOrOffline(AppAction.Delete, OfflineOperation.VaultRequest, ex);
            SetStatus(InfoBarSeverity.Error, "Operation failed", DriveVaultService.FormatError(ex));
            SetStatus(InfoBarSeverity.Error, "Operation failed", ErrorText.FormatError(ex));
        }
        finally
        {
            _isBusy = false;
            BusyRing.IsActive = false;
            BusyRing.Visibility = Visibility.Collapsed;
            UpdateButtons();
        }
    }

    private void UpdateButtons()
    {
        var ready = !_isBusy && _vault is not null;
        RestoreButton.IsEnabled = ready && TrashListView.SelectedItem is not null;
        DeleteForeverButton.IsEnabled = ready && TrashListView.SelectedItem is not null;
        EmptyTrashButton.IsEnabled = ready && _items.Count > 0;
    }

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Title = title;
        StatusBar.Message = message;
        StatusBar.IsOpen = true;
    }
}
