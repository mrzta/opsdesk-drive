using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record TrashItemViewModel(DriveItemViewModel Item, long ExpiresAtUnix)
{
    public string NodeId => Item.NodeId;

    public string Name => Item.Name;

    public bool IsDir => Item.IsDir;

    public string IconGlyph => Item.IconGlyph;

    public SolidColorBrush IconBrush => Item.IconBrush;

    public string DetailText
    {
        get
        {
            var left = PresentationFormat.FormatDaysLeft(ExpiresAtUnix, DateTimeOffset.UtcNow.ToUnixTimeSeconds());
            return IsDir ? left : $"{Item.FormattedSize}  \u00B7  {left}";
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

    /// <summary>For somebody who may not delete for good, as in a folder that is another person's.</summary>
    public void OnlyRestores(bool only) =>
        DeleteForeverButton.Visibility = EmptyTrashButton.Visibility = only ? Visibility.Collapsed : Visibility.Visible;

    public void Clear()
    {
        _items.Clear();
        StatusBar.IsOpen = false;
    }

    public async Task RefreshAsync()
    {
        if (_vault is null)
        {
            return;
        }

        await RunBusyAsync(LoadItemsAsync);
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
                new DriveItemViewModel(
                    item.NodeId, item.ParentId, item.IsDir, item.Name, item.Name, item.SizeBytes, string.Empty, 0, 0),
                item.ExpiresAt));
        }
        EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        UpdateButtons();
    }

    private void OnTrashSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        UpdateButtons();
    }

    private List<TrashItemViewModel> Selected => TrashListView.SelectedItems.OfType<TrashItemViewModel>().ToList();

    private static string Named(IReadOnlyList<TrashItemViewModel> items) =>
        items.Count == 1 ? $"\"{items[0].Name}\"" : $"{items.Count} items";

    private async void OnRestoreClick(object sender, RoutedEventArgs e)
    {
        var selected = Selected;
        if (_vault is null || selected.Count == 0)
        {
            return;
        }

        await RunBusyAsync(async () =>
        {
            var incomplete = false;
            try
            {
                foreach (var item in selected)
                {
                    incomplete |= (await _vault.RestoreFromTrashAsync(item.NodeId, includeContents: true)).Incomplete.Length > 0;
                    AppEventLog.Current.LogItemRestored(RestoreSource.Trash, 1);
                }
            }
            finally
            {
                // Also after a failure halfway, to show what is left.
                await LoadItemsAsync();
            }
            SetStatus(
                incomplete ? InfoBarSeverity.Warning : InfoBarSeverity.Success,
                "Restored",
                $"{Named(selected)} {(selected.Count == 1 ? "is" : "are")} back where {(selected.Count == 1 ? "it was" : "they were")}" +
                (incomplete ? ", but not everything inside could be restored." : "."));
        });
    }

    private async void OnDeleteForeverClick(object sender, RoutedEventArgs e)
    {
        var selected = Selected;
        if (_vault is null || selected.Count == 0)
        {
            return;
        }

        var confirm = new ContentDialog
        {
            Title = $"Delete {Named(selected)} forever?",
            Content = new TextBlock
            {
                Text = (selected.Any(item => item.IsDir) ? "Everything in a folder goes with it. " : string.Empty) +
                    "Nobody can bring it back.",
                TextWrapping = TextWrapping.Wrap,
            },
            PrimaryButtonText = "Delete forever",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
        };

        if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync(async () =>
        {
            try
            {
                foreach (var item in selected)
                {
                    var count = await _vault.DeleteForeverAsync(item.NodeId);
                    AppEventLog.Current.LogItemDeleted(DeleteKind.Permanent, (int)Math.Min(count, int.MaxValue));
                }
            }
            finally
            {
                await LoadItemsAsync();
            }
            SetStatus(InfoBarSeverity.Success, "Deleted forever", $"{Named(selected)} {(selected.Count == 1 ? "is" : "are")} gone.");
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

        await RunBusyAsync(async () =>
        {
            var count = await _vault.EmptyTrashAsync();
            AppEventLog.Current.LogItemDeleted(DeleteKind.Permanent, (int)Math.Min(count, int.MaxValue));
            await LoadItemsAsync();
            // A folder stays while something in it is not in the trash.
            SetStatus(
                _items.Count == 0 ? InfoBarSeverity.Success : InfoBarSeverity.Warning,
                "Deleted forever",
                _items.Count == 0
                    ? "The trash is empty."
                    : "What is left still holds files that are not in the trash.");
        });
    }

    private async Task RunBusyAsync(Func<Task> action)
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
            SetStatus(InfoBarSeverity.Error, "That did not work", ErrorText.FormatError(ex));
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
        RestoreButton.IsEnabled = ready && TrashListView.SelectedItems.Count > 0;
        DeleteForeverButton.IsEnabled = ready && TrashListView.SelectedItems.Count > 0;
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
