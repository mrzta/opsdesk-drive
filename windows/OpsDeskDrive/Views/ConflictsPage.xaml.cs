using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record ConflictRowViewModel(ConflictPair Pair)
{
    public string CopyName => Pair.ConflictingCopy.Name;

    public string CopyDetails =>
        $"{Pair.ConflictingCopy.FormattedUpdatedAt} · {Pair.ConflictingCopy.FormattedSize}";

    public string OriginalName => Pair.Original?.Name ?? Pair.OriginalName;

    public bool HasOriginal => Pair.Original is not null;

    public string OriginalDetails => Pair.Original is { } original
        ? $"{original.FormattedUpdatedAt} · {original.FormattedSize}"
        : "Not found in this folder.";
}

public sealed partial class ConflictsPage : UserControl
{
    private readonly ObservableCollection<ConflictRowViewModel> _items = new();
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _isBusy;
    private bool _loading;

    public ConflictsPage()
    {
        InitializeComponent();
        ConflictsListView.ItemsSource = _items;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public async Task LoadAsync()
    {
        if (_vault is null || _isBusy || _loading)
        {
            return;
        }

        _loading = true;
        RefreshButton.IsEnabled = false;
        try
        {
            await LoadItemsAsync();
        }
        catch (Exception ex)
        {
            ShowError("Could not load conflicts", ex);
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = !_isBusy;
        }
    }

    private async Task LoadItemsAsync()
    {
        if (_vault is null)
        {
            return;
        }

        var nodes = await _vault.ListNodesAsync();
        var pairs = ConflictResolver.FindPairs(nodes);
        _items.Clear();
        foreach (var pair in pairs)
        {
            _items.Add(new ConflictRowViewModel(pair));
        }
        EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await LoadAsync();
    }

    private async void OnKeepThisClick(object sender, RoutedEventArgs e)
    {
        var vault = _vault;
        if (vault is null || RowFromButton(sender) is not { } row)
        {
            return;
        }

        var pair = row.Pair;
        var original = pair.Original;
        if (original is null)
        {
            SetStatus(
                InfoBarSeverity.Informational,
                "Nothing to remove",
                $"The original of '{pair.ConflictingCopy.Name}' is not in this folder.");
            return;
        }

        var confirmed = await ConfirmAsync(
            "Keep this one",
            $"Keep '{pair.ConflictingCopy.Name}' and move '{original.Name}' to the trash? The original can be restored from the trash for 30 days.",
            "Keep this one");
        if (!confirmed)
        {
            return;
        }

        await RunBusyAsync("Moving the original to the trash...", async () =>
        {
            await vault.DeleteNodeAsync(original.NodeId);
            SetStatus(
                InfoBarSeverity.Success,
                "Kept the conflicting copy",
                $"Moved '{original.Name}' to the trash.");
            await LoadItemsAsync();
        });
    }

    private async void OnKeepOtherClick(object sender, RoutedEventArgs e)
    {
        var vault = _vault;
        if (vault is null || RowFromButton(sender) is not { } row || row.Pair.Original is not { } original)
        {
            return;
        }

        var copy = row.Pair.ConflictingCopy;
        var confirmed = await ConfirmAsync(
            "Keep the other",
            $"Keep '{original.Name}' and move '{copy.Name}' to the trash? The conflicting copy can be restored from the trash for 30 days.",
            "Keep the other");
        if (!confirmed)
        {
            return;
        }

        await RunBusyAsync("Moving the conflicting copy to the trash...", async () =>
        {
            await vault.DeleteNodeAsync(copy.NodeId);
            SetStatus(
                InfoBarSeverity.Success,
                "Kept the original",
                $"Moved '{copy.Name}' to the trash.");
            await LoadItemsAsync();
        });
    }

    private void OnKeepBothClick(object sender, RoutedEventArgs e)
    {
        if (RowFromButton(sender) is not { } row)
        {
            return;
        }

        SetStatus(
            InfoBarSeverity.Success,
            "Both files kept",
            row.Pair.Original is { } original
                ? $"'{original.Name}' and '{row.CopyName}' are both still in your drive."
                : $"'{row.CopyName}' is still in your drive.");
    }

    private static ConflictRowViewModel? RowFromButton(object sender) =>
        (sender as FrameworkElement)?.DataContext as ConflictRowViewModel;

    private async Task<bool> ConfirmAsync(string title, string message, string primaryButtonText)
    {
        var confirm = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = title,
            Content = new TextBlock { Text = message, TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = primaryButtonText,
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
        };
        return await DialogForm.ShowAsync(confirm) == ContentDialogResult.Primary;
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
        RefreshButton.IsEnabled = false;
        try
        {
            await action();
        }
        catch (Exception ex)
        {
            ShowError("Operation failed", ex);
        }
        finally
        {
            _isBusy = false;
            BusyRing.IsActive = false;
            BusyRing.Visibility = Visibility.Collapsed;
            RefreshButton.IsEnabled = !_loading;
        }
    }

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        PageStatus.Severity = severity;
        PageStatus.Title = title;
        PageStatus.Message = message;
        PageStatus.IsOpen = true;
    }

    private void ShowError(string title, Exception ex)
    {
        if (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
            return;
        }
        SetStatus(InfoBarSeverity.Error, title, DriveVaultService.FormatError(ex));
        SetStatus(InfoBarSeverity.Error, title, ErrorText.FormatError(ex));
    }
}
