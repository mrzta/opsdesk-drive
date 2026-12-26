using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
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
    public string IconGlyph => IsDir ? "\uE8B7" : "\uE8A5";

    public string FormattedSize => IsDir ? "-" : FormatBytes(SizeBytes);

    public string DaysLeft
    {
        get
        {
            var remaining = (ExpiresAtUnix - DateTimeOffset.UtcNow.ToUnixTimeSeconds()) / 86400;
            return remaining > 0 ? remaining.ToString() : "Today";
        }
    }

    private static string FormatBytes(ulong bytes)
    {
        const double KiB = 1024.0;
        const double MiB = KiB * 1024.0;
        const double GiB = MiB * 1024.0;

        return bytes switch
        {
            >= (ulong)GiB => $"{bytes / GiB:F2} GiB",
            >= (ulong)MiB => $"{bytes / MiB:F2} MiB",
            >= (ulong)KiB => $"{bytes / KiB:F1} KiB",
            _ => $"{bytes} B",
        };
    }
}

public sealed partial class TrashView : UserControl
{
    private readonly ObservableCollection<TrashItemViewModel> _items = new();
    private DriveVaultService? _vault;
    private bool _isBusy;

    public TrashView()
    {
        InitializeComponent();
        TrashListView.ItemsSource = _items;
    }

    public void Initialize(DriveVaultService vault)
    {
        _vault = vault;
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
        foreach (var item in items)
        {
            _items.Add(new TrashItemViewModel(
                item.NodeId,
                item.Name,
                item.IsDir,
                item.SizeBytes,
                item.ExpiresAt));
        }
        EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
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
                IsChecked = false,
            };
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
            if (await confirm.ShowAsync() != ContentDialogResult.Primary)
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
        return await dialog.ShowAsync();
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

        if (await confirm.ShowAsync() != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync($"Permanently deleting '{selected.Name}'...", async () =>
        {
            var count = await _vault.DeleteForeverAsync(selected.NodeId);
            SetStatus(
                InfoBarSeverity.Success,
                "Deleted forever",
                $"Permanently deleted {count} item(s).");
            await LoadItemsAsync();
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
            SetStatus(InfoBarSeverity.Error, "Operation failed", DriveVaultService.FormatError(ex));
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
    }

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Title = title;
        StatusBar.Message = message;
        StatusBar.IsOpen = true;
    }
}
