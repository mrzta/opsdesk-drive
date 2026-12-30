using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record StarredRowViewModel(DriveItemViewModel Item)
{
    public string Name => Item.Name;

    public string IconGlyph => Item.IconGlyph;

    public SolidColorBrush IconBrush => Item.IconBrush;

    public bool CanPreview => !Item.IsDir;

    public string DetailText => Item.IsDir
        ? PresentationFormat.FolderOf(Item.Path)
        : $"{PresentationFormat.FolderOf(Item.Path)}  \u00B7  {Item.FormattedSize}";
}

public sealed partial class StarredPage : UserControl
{
    private readonly ObservableCollection<StarredRowViewModel> _rows = new();
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loading;

    public event Action<DriveItemViewModel>? OpenRequested;

    public event Action<DriveItemViewModel>? ShowInFolderRequested;

    public StarredPage()
    {
        InitializeComponent();
        StarredListView.ItemsSource = _rows;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public void Clear()
    {
        _rows.Clear();
        PageStatus.IsOpen = false;
    }

    public async Task LoadAsync()
    {
        if (_vault is null || _loading)
        {
            return;
        }
        _loading = true;
        RefreshButton.IsEnabled = false;
        PageStatus.IsOpen = false;
        try
        {
            var items = await _vault.ListStarredAsync();
            _rows.Clear();
            foreach (var item in items
                .OrderByDescending(item => item.IsDir)
                .ThenBy(item => item.Name, StringComparer.CurrentCultureIgnoreCase))
            {
                _rows.Add(new StarredRowViewModel(item));
            }
            ShowWhetherEmpty();
        }
        catch (Exception ex)
        {
            ShowError("Could not load Starred", ex);
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await LoadAsync();

    private void OnDoubleTapped(object sender, DoubleTappedRoutedEventArgs e) => OnOpenClick(e.OriginalSource, e);

    private void OnOpenClick(object sender, RoutedEventArgs e)
    {
        if (RowFrom(sender) is { } row)
        {
            OpenRequested?.Invoke(row.Item);
        }
    }

    private async void OnPreviewClick(object sender, RoutedEventArgs e)
    {
        if (_vault is not null && RowFrom(sender) is { } row)
        {
            await PreviewDialog.OpenAsync(
                _vault, _rows.Select(each => each.Item).ToList(), row.Item.NodeId, XamlRoot);
        }
    }

    private void OnShowInFolderClick(object sender, RoutedEventArgs e)
    {
        if (RowFrom(sender) is { } row)
        {
            ShowInFolderRequested?.Invoke(row.Item);
        }
    }

    private async void OnRemoveStarClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || sender is not Button button || RowFrom(sender) is not { } row)
        {
            return;
        }
        button.IsEnabled = false;
        try
        {
            await _vault.SetStarredAsync(row.Item.NodeId, false);
            _rows.Remove(row);
            ShowWhetherEmpty();
        }
        catch (Exception ex)
        {
            ShowError("Could not remove the star", ex);
        }
        finally
        {
            // The list uses the button again for another file.
            button.IsEnabled = true;
        }
    }

    private static StarredRowViewModel? RowFrom(object sender) =>
        (sender as FrameworkElement)?.DataContext as StarredRowViewModel;

    private void ShowWhetherEmpty() =>
        EmptyStateText.Visibility = _rows.Count == 0 ? Visibility.Visible : Visibility.Collapsed;

    private void ShowError(string title, Exception ex)
    {
        if (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
            return;
        }
        PageStatus.Severity = InfoBarSeverity.Error;
        PageStatus.Title = title;
        PageStatus.Message = ErrorText.FormatError(ex);
        PageStatus.IsOpen = true;
    }
}
