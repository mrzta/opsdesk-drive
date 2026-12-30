using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;
using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

internal enum ThumbnailState
{
    None,
    Loading,
    Loaded,
    Failed,
}

/// <summary>One tile in the grid, including its optional in-memory picture.</summary>
public sealed class GridTile : INotifyPropertyChanged
{
    private DriveItemViewModel _item;
    private ImageSource? _thumbnail;
    private bool _loading;

    public GridTile(DriveItemViewModel item)
    {
        _item = item;
    }

    public event PropertyChangedEventHandler? PropertyChanged;

    public DriveItemViewModel Item => _item;

    public string Title => _item.Title;

    public string Subtitle => _item.IsDir
        ? _item.KindLabel
        : $"{_item.KindLabel} \u00B7 {_item.FormattedSize}";

    public string IconGlyph => _item.IconGlyph;

    public Brush IconBrush => _item.IconBrush;

    public ImageSource? Thumbnail => _thumbnail;

    public Visibility ThumbnailVisibility => _thumbnail is null ? Visibility.Collapsed : Visibility.Visible;

    public bool Loading => _loading;

    public Visibility LoadingVisibility => _loading ? Visibility.Visible : Visibility.Collapsed;

    internal ThumbnailState State { get; set; }

    public void UpdateItem(DriveItemViewModel item)
    {
        if (ReferenceEquals(_item, item))
        {
            return;
        }
        _item = item;
        Raise(nameof(Title));
        Raise(nameof(Subtitle));
        Raise(nameof(IconGlyph));
        Raise(nameof(IconBrush));
    }

    public void SetLoading(bool loading)
    {
        if (_loading == loading)
        {
            return;
        }
        _loading = loading;
        Raise(nameof(Loading));
        Raise(nameof(LoadingVisibility));
    }

    public void ShowThumbnail(ImageSource image)
    {
        _thumbnail = image;
        _loading = false;
        State = ThumbnailState.Loaded;
        Raise(nameof(Thumbnail));
        Raise(nameof(ThumbnailVisibility));
        Raise(nameof(Loading));
        Raise(nameof(LoadingVisibility));
    }

    public void ClearThumbnail()
    {
        _thumbnail = null;
        _loading = false;
        State = ThumbnailState.None;
        Raise(nameof(Thumbnail));
        Raise(nameof(ThumbnailVisibility));
        Raise(nameof(Loading));
        Raise(nameof(LoadingVisibility));
    }

    private void Raise([CallerMemberName] string? name = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
}

public sealed partial class FilesGrid : UserControl
{
    private readonly ObservableCollection<GridTile> _tiles = new();
    private readonly Dictionary<string, GridTile> _tileById = new(StringComparer.Ordinal);
    private readonly Dictionary<string, CancellationTokenSource> _requests = new(StringComparer.Ordinal);

    private ThumbnailService? _thumbnails;
    private ObservableCollection<DriveItemViewModel>? _shown;
    private ListView? _listView;
    private Button? _modeButton;
    private AppSettings? _settings;
    private Action<DriveItemViewModel>? _open;
    private Action<object, KeyRoutedEventArgs>? _keyDown;
    private Action<UIElement, ContextRequestedEventArgs>? _contextRequested;
    private Action? _sessionEnded;
    private ScrollViewer? _scrollViewer;
    private string? _folder;
    private string _search = string.Empty;
    private bool _folderSet;
    private bool _isGridMode;
    private bool _pageVisible;
    private bool _syncingSelection;
    private bool _syncQueued;
    private bool _visibilityQueued;
    private bool _problemShown;
    private bool _disposed;

    public FilesGrid()
    {
        InitializeComponent();
        ItemsGrid.ItemsSource = _tiles;
        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
        SizeChanged += OnSizeChanged;
        ItemsGrid.ContainerContentChanging += OnContainerContentChanging;
    }

    public void Initialize(
        DriveVaultService vault,
        ObservableCollection<DriveItemViewModel> shown,
        ListView listView,
        Button modeButton,
        AppSettings settings,
        Action<DriveItemViewModel> open,
        Action<object, KeyRoutedEventArgs> keyDown,
        Action<UIElement, ContextRequestedEventArgs> contextRequested,
        Action sessionEnded)
    {
        _shown = shown;
        _listView = listView;
        _modeButton = modeButton;
        _settings = settings;
        _open = open;
        _keyDown = keyDown;
        _contextRequested = contextRequested;
        _sessionEnded = sessionEnded;
        _isGridMode = settings.FilesGridView;
        _thumbnails = new ThumbnailService(vault);

        _shown.CollectionChanged += OnShownChanged;
        _listView.SelectionChanged += OnListSelectionChanged;
        SyncTiles();
        ApplyMode();
    }

    public void ToggleViewMode()
    {
        if (_settings is null || _disposed)
        {
            return;
        }
        _isGridMode = !_isGridMode;
        _settings.FilesGridView = _isGridMode;
        AppSettingsService.Save(_settings);
        ApplyMode();
    }

    /// <summary>Called when the shown folder or search changes, so old previews stop at once.</summary>
    public void SetFolder(string? folder, string search)
    {
        if (_folderSet && _folder == folder && _search == search)
        {
            return;
        }
        _folderSet = true;
        _folder = folder;
        _search = search;
        StopThumbnailWork(clearThumbnails: true);
        if (_isGridMode && _pageVisible)
        {
            ScheduleVisibleUpdate();
        }
    }

    public void SetPageVisible(bool visible)
    {
        if (_pageVisible == visible)
        {
            return;
        }
        _pageVisible = visible;
        if (!visible)
        {
            StopThumbnailWork(clearThumbnails: true);
        }
        else if (_isGridMode)
        {
            ScheduleVisibleUpdate();
        }
    }

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }
        _disposed = true;
        if (_shown is not null)
        {
            _shown.CollectionChanged -= OnShownChanged;
        }
        if (_listView is not null)
        {
            _listView.SelectionChanged -= OnListSelectionChanged;
        }
        if (_scrollViewer is not null)
        {
            _scrollViewer.ViewChanged -= OnScrollViewChanged;
            _scrollViewer = null;
        }
        StopThumbnailWork(clearThumbnails: true);
        _thumbnails?.Dispose();
        _thumbnails = null;
        _tiles.Clear();
        _tileById.Clear();
    }

    private void ApplyMode()
    {
        if (_modeButton is not null)
        {
            var other = _isGridMode ? "Show as a list" : "Show as a grid";
            ((FontIcon)_modeButton.Content).Glyph = _isGridMode ? "\uE8FD" : "\uE80A";
            AutomationProperties.SetName(_modeButton, other);
            ToolTipService.SetToolTip(_modeButton, other);
        }
        if (_listView is not null)
        {
            _listView.Visibility = _isGridMode ? Visibility.Collapsed : Visibility.Visible;
        }
        Visibility = _isGridMode ? Visibility.Visible : Visibility.Collapsed;
        if (!_isGridMode)
        {
            StopThumbnailWork(clearThumbnails: true);
        }
        else if (_pageVisible)
        {
            ScheduleVisibleUpdate();
        }
    }

    private void OnShownChanged(object? sender, NotifyCollectionChangedEventArgs e)
    {
        if (_disposed || _syncQueued)
        {
            return;
        }
        _syncQueued = true;
        if (!DispatcherQueue.TryEnqueue(() =>
        {
            if (!_disposed)
            {
                SyncTiles();
            }
            else
            {
                _syncQueued = false;
            }
        }))
        {
            _syncQueued = false;
        }
    }

    private void SyncTiles()
    {
        _syncQueued = false;
        if (_disposed || _shown is null || _thumbnails is null)
        {
            return;
        }

        var previous = new Dictionary<string, GridTile>(_tileById, StringComparer.Ordinal);
        var keep = new Dictionary<string, GridTile>(StringComparer.Ordinal);
        var next = new List<GridTile>(_shown.Count);
        foreach (var item in _shown)
        {
            if (!previous.TryGetValue(item.NodeId, out var tile))
            {
                tile = new GridTile(item);
            }
            else
            {
                if (tile.Item.Version != item.Version || tile.Item.SizeBytes != item.SizeBytes)
                {
                    CancelRequest(item.NodeId, resetTile: true);
                    tile.ClearThumbnail();
                    _thumbnails.Remove(item.NodeId);
                }
                tile.UpdateItem(item);
            }
            keep[item.NodeId] = tile;
            next.Add(tile);
        }

        foreach (var id in previous.Keys.Where(id => !keep.ContainsKey(id)).ToList())
        {
            CancelRequest(id, resetTile: false);
            _thumbnails.Remove(id);
        }

        _tileById.Clear();
        foreach (var pair in keep)
        {
            _tileById[pair.Key] = pair.Value;
        }

        _syncingSelection = true;
        try
        {
            _tiles.Clear();
            foreach (var tile in next)
            {
                _tiles.Add(tile);
            }
        }
        finally
        {
            _syncingSelection = false;
        }

        if (next.Count == 0)
        {
            StopThumbnailWork(clearThumbnails: true);
        }
        SyncGridSelectionFromList();
        ScheduleVisibleUpdate();
    }

    private void OnListSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_syncingSelection || _disposed)
        {
            return;
        }
        SyncGridSelectionFromList();
    }

    private void SyncGridSelectionFromList()
    {
        if (_listView is null || _disposed)
        {
            return;
        }
        _syncingSelection = true;
        try
        {
            var selected = _listView.SelectedItems.OfType<DriveItemViewModel>()
                .Select(item => item.NodeId)
                .ToHashSet(StringComparer.Ordinal);
            ItemsGrid.SelectedItems.Clear();
            foreach (var tile in _tiles)
            {
                if (selected.Contains(tile.Item.NodeId))
                {
                    ItemsGrid.SelectedItems.Add(tile);
                }
            }
        }
        finally
        {
            _syncingSelection = false;
        }
    }

    private void OnGridSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_syncingSelection || _listView is null || _disposed)
        {
            return;
        }
        _syncingSelection = true;
        try
        {
            var items = ItemsGrid.SelectedItems.OfType<GridTile>()
                .Select(tile => (object)tile.Item)
                .ToList();
            _listView.SelectedItems.Clear();
            foreach (var item in items)
            {
                _listView.SelectedItems.Add(item);
            }
        }
        finally
        {
            _syncingSelection = false;
        }
    }

    private void OnGridDoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        if (TileFrom(e.OriginalSource) is { } tile && _open is not null)
        {
            e.Handled = true;
            _open(tile.Item);
        }
    }

    private void OnGridKeyDown(object sender, KeyRoutedEventArgs e) => _keyDown?.Invoke(ItemsGrid, e);

    private void OnGridContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        if (_contextRequested is null)
        {
            return;
        }
        var tile = TileFrom(e.OriginalSource);
        if (tile is not null && !ItemsGrid.SelectedItems.Contains(tile))
        {
            ItemsGrid.SelectedItems.Clear();
            ItemsGrid.SelectedItems.Add(tile);
        }
        _contextRequested(ItemsGrid, e);
    }

    private static GridTile? TileFrom(object? source)
    {
        if (source is FrameworkElement element)
        {
            if (element.DataContext is GridTile fromElement)
            {
                return fromElement;
            }
            if (element is GridViewItem { Content: GridTile fromItem })
            {
                return fromItem;
            }
        }
        if (source is GridViewItem item && item.Content is GridTile content)
        {
            return content;
        }
        return null;
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        if (_disposed)
        {
            return;
        }
        AttachScrollViewer();
        ScheduleVisibleUpdate();
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        if (_disposed)
        {
            return;
        }
        if (_scrollViewer is not null)
        {
            _scrollViewer.ViewChanged -= OnScrollViewChanged;
            _scrollViewer = null;
        }
        StopThumbnailWork(clearThumbnails: true);
    }

    private void OnSizeChanged(object sender, SizeChangedEventArgs e) => ScheduleVisibleUpdate();

    private void OnScrollViewChanged(object? sender, ScrollViewerViewChangedEventArgs e) => ScheduleVisibleUpdate();

    private void OnContainerContentChanging(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (!args.InRecycleQueue && args.Phase == 0)
        {
            ScheduleVisibleUpdate();
        }
    }

    private void AttachScrollViewer()
    {
        if (_scrollViewer is not null)
        {
            return;
        }
        _scrollViewer = FindDescendant<ScrollViewer>(ItemsGrid);
        if (_scrollViewer is not null)
        {
            _scrollViewer.ViewChanged += OnScrollViewChanged;
        }
    }

    private static T? FindDescendant<T>(DependencyObject root) where T : DependencyObject
    {
        var count = VisualTreeHelper.GetChildrenCount(root);
        for (var i = 0; i < count; i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            if (child is T found)
            {
                return found;
            }
            var nested = FindDescendant<T>(child);
            if (nested is not null)
            {
                return nested;
            }
        }
        return null;
    }

    private void ScheduleVisibleUpdate()
    {
        if (_disposed || _visibilityQueued)
        {
            return;
        }
        _visibilityQueued = true;
        if (!DispatcherQueue.TryEnqueue(() =>
        {
            _visibilityQueued = false;
            if (!_disposed)
            {
                UpdateVisibleThumbnails();
            }
        }))
        {
            _visibilityQueued = false;
        }
    }

    private void UpdateVisibleThumbnails()
    {
        if (_disposed || !_isGridMode || !_pageVisible || _thumbnails is null ||
            Visibility != Visibility.Visible || _tiles.Count == 0)
        {
            return;
        }
        if (ItemsGrid.ItemsPanelRoot is not ItemsWrapGrid panel)
        {
            return;
        }
        var first = panel.FirstVisibleIndex;
        var last = panel.LastVisibleIndex;
        if (first < 0 || last < first)
        {
            return;
        }
        first = Math.Max(0, first);
        last = Math.Min(_tiles.Count - 1, last);
        if (last < first)
        {
            return;
        }

        var visible = new HashSet<string>(StringComparer.Ordinal);
        for (var i = first; i <= last; i++)
        {
            var tile = _tiles[i];
            visible.Add(tile.Item.NodeId);
            EnsureThumbnail(tile);
        }
        foreach (var id in _requests.Keys.ToList())
        {
            if (!visible.Contains(id))
            {
                CancelRequest(id, resetTile: true);
            }
        }
    }

    private void EnsureThumbnail(GridTile tile)
    {
        if (_thumbnails is null || tile.State != ThumbnailState.None)
        {
            return;
        }
        if (!ThumbnailRules.CanThumbnail(tile.Item.IsDir, tile.Item.Name, tile.Item.MimeType, tile.Item.SizeBytes))
        {
            tile.State = ThumbnailState.Failed;
            return;
        }
        if (_thumbnails.TryGetCached(tile.Item.NodeId, out var cached) && cached is not null)
        {
            tile.ShowThumbnail(cached);
            return;
        }
        if (_requests.ContainsKey(tile.Item.NodeId))
        {
            return;
        }

        var cts = new CancellationTokenSource();
        _requests[tile.Item.NodeId] = cts;
        tile.State = ThumbnailState.Loading;
        tile.SetLoading(true);
        _ = LoadTileThumbnailAsync(tile, cts);
    }

    private async Task LoadTileThumbnailAsync(GridTile tile, CancellationTokenSource cts)
    {
        var id = tile.Item.NodeId;
        ImageSource? image = null;
        Exception? error = null;
        try
        {
            if (_thumbnails is not null)
            {
                image = await _thumbnails.LoadAsync(tile.Item, cts.Token);
            }
        }
        catch (OperationCanceledException)
        {
            // Leaving the folder or moving the tile out of view.
        }
        catch (Exception ex)
        {
            error = ex;
        }

        var current = _requests.TryGetValue(id, out var active) && ReferenceEquals(active, cts);
        if (current)
        {
            _requests.Remove(id);
        }
        var canceled = cts.IsCancellationRequested;
        cts.Dispose();

        if (!current || _disposed)
        {
            return;
        }
        if (canceled)
        {
            tile.ClearThumbnail();
            return;
        }
        if (image is not null && error is null)
        {
            tile.ShowThumbnail(image);
            return;
        }

        tile.SetLoading(false);
        tile.State = ThumbnailState.Failed;
        if (error is not null)
        {
            if (DriveVaultService.IsUnauthorized(error))
            {
                _sessionEnded?.Invoke();
                return;
            }
            ShowThumbnailProblem();
        }
    }

    private void ShowThumbnailProblem()
    {
        if (_problemShown)
        {
            return;
        }
        _problemShown = true;
        ThumbnailProblem.IsOpen = true;
    }

    private void CancelRequest(string id, bool resetTile)
    {
        if (!_requests.TryGetValue(id, out var cts))
        {
            return;
        }
        _requests.Remove(id);
        cts.Cancel();
        if (resetTile && _tileById.TryGetValue(id, out var tile))
        {
            tile.ClearThumbnail();
        }
    }

    private void StopThumbnailWork(bool clearThumbnails)
    {
        foreach (var id in _requests.Keys.ToList())
        {
            if (_requests.TryGetValue(id, out var cts))
            {
                _requests.Remove(id);
                cts.Cancel();
            }
        }
        _thumbnails?.Reset();
        if (!clearThumbnails)
        {
            return;
        }
        foreach (var tile in _tiles)
        {
            tile.ClearThumbnail();
        }
        _problemShown = false;
        ThumbnailProblem.IsOpen = false;
    }
}
