using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Windows.System;
using Windows.UI.Core;

namespace OpsDeskDrive.Views;

/// <summary>What the pages with photos leave to the window.</summary>
internal interface IPhotoHost
{
    Task SaveCopiesAsync(IReadOnlyList<NodeSummary> photos);
    Task ShareLinkAsync(NodeSummary photo);
    /// <returns>Those that are in the trash now. It has told about the others.</returns>
    Task<IReadOnlyCollection<string>> TrashAsync(IReadOnlyList<NodeSummary> photos);
    /// <summary>Whether somebody looks at one photo right now.</summary>
    bool IsViewing { get; }
    void ShowInDrive(NodeSummary photo);
    void ShowPhotos(IReadOnlyList<NodeSummary> photos, NodeSummary first);
    void Tell(string title, string message = "");
    void Failed(string title, Exception problem);
    void ShowFullScreen(bool full);
}

/// <summary>All photos and videos of the drive by month and day, and the albums.</summary>
public sealed partial class PhotosPage : UserControl
{
    /// <summary>Below this size there are only headings for months, as days would mostly be gaps.</summary>
    private const double OnlyMonthsBelow = 130;
    private const double RoomForOneLine = 700;
    private const double RoomForSelection = 610;
    private const double RoomForTakeOut = 105;
    /// <summary>How often dates that were found show up while more are looked for.</summary>
    private static readonly TimeSpan ShowDatesEvery = TimeSpan.FromSeconds(45);
    private const double RoomForWords = 640;

    private readonly HashSet<string> _lookedInto = new(StringComparer.Ordinal);
    private DriveVaultService? _vault;
    private PhotoPreviews? _previews;
    private IPhotoHost? _host;
    private AppSettings? _settings;
    private Func<string, Task<IReadOnlyList<string>>>? _find;

    /// <summary>On their way to the trash, so not shown any more.</summary>
    private readonly HashSet<string> _leaving = new(StringComparer.Ordinal);
    private Dictionary<string, NodeSummary> _byId = new(StringComparer.OrdinalIgnoreCase);
    private string _words = string.Empty;
    private string _albumsShown = string.Empty;
    private (bool? Own, string? Album, object? View, string Words) _shownWhat;
    private bool _findingDates;
    private IReadOnlyList<NodeSummary> _photos = [];
    private IReadOnlyList<PhotoDay> _days = [];
    private List<PhotoGroup> _groups = [];
    private List<PhotoTile> _tiles = [];
    private PhotoAlbum? _album;
    private PhotoTile? _rangeFrom;
    private ScrollViewer? _scroller;
    private bool _loading;
    private bool _again;
    private bool _onlyMonths;
    private bool _scrubbing;
    private int _search;

    public PhotosPage()
    {
        InitializeComponent();
    }

    /// <summary>After the photos were loaded again.</summary>
    internal event Action? Changed;

    internal IReadOnlyList<PhotoAlbum> Albums { get; private set; } = [];

    internal void Initialize(
        DriveVaultService vault, PhotoPreviews previews, IPhotoHost host, AppSettings settings,
        Func<string, Task<IReadOnlyList<string>>> find)
    {
        _vault = vault;
        _previews = previews;
        _host = host;
        _settings = settings;
        _find = find;
        SizeSlider.Value = Math.Clamp(settings.PhotoSize, SizeSlider.Minimum, SizeSlider.Maximum);
    }

    private static DateOnly Today => DateOnly.FromDateTime(DateTime.Now);

    internal NodeSummary? Find(string nodeId) => _byId.GetValueOrDefault(nodeId);

    // -------------------------------------------------------------------------
    // Loading
    // -------------------------------------------------------------------------

    internal async Task LoadAsync()
    {
        if (_vault is null || !_vault.IsConnected)
        {
            return;
        }
        if (_loading)
        {
            // Something changed while the list was on its way.
            _again = true;
            return;
        }
        _loading = true;
        LoadingRing.IsActive = _photos.Count == 0;
        var session = _vault.SessionToken;
        try
        {
            do
            {
                _again = false;
                session = _vault.SessionToken;
                var photos = await _vault.ListPhotosAsync();
                var days = await Task.Run(() => PhotoTimeline.Days(photos, Today));
                if (_vault.SessionToken != session)
                {
                    // Somebody else has signed in meanwhile, or nobody.
                    _again = _vault.IsConnected;
                    continue;
                }
                if (_again)
                {
                    // It is out of date already, such as after a delete that it does not know of.
                    continue;
                }
                LoadingRing.IsActive = false;
                Take(photos, days);
            }
            while (_again);
        }
        catch (Exception ex)
        {
            // What went wrong for somebody who has signed out is not about who is here now.
            if (_vault.IsConnected && _vault.SessionToken == session)
            {
                _host?.Failed("Could not load your photos", ex);
            }
        }
        finally
        {
            _loading = false;
            LoadingRing.IsActive = false;
        }
        _ = FindDatesAsync();
    }

    private void Take(IReadOnlyList<NodeSummary> photos, IReadOnlyList<PhotoDay> days)
    {
        if (_leaving.Count > 0)
        {
            photos = photos.Where(photo => !_leaving.Contains(photo.NodeId)).ToList();
            days = PhotoTimeline.Days(photos, Today);
        }
        _photos = photos;
        _byId = photos.ToDictionary(photo => photo.NodeId, StringComparer.OrdinalIgnoreCase);
        _days = days;
        Albums = PhotoTimeline.Albums(days);
        if (_album is not null)
        {
            // Its last photo may have been taken out, here or on another device.
            _album = Albums.FirstOrDefault(album => album.Name == _album.Name && album.Own == _album.Own);
        }
        ShowChosen();
        Changed?.Invoke();
    }

    /// <summary>
    /// Looks once into each photo and video that has no date, such as videos that a computer uploaded, while
    /// the page is open. It fetches a small part of them.
    /// </summary>
    private async Task FindDatesAsync()
    {
        // It fetches a part of each, so only where that costs nothing.
        if (_vault is null || _findingDates || PhotoPreviews.IsMetered)
        {
            return;
        }
        _findingDates = true;
        var found = 0;
        var shown = DateTimeOffset.UtcNow;
        try
        {
            if (_lookedInto.Count == 0)
            {
                _lookedInto.UnionWith(await Task.Run(PhotoPreviews.ReadWithoutDate));
            }
            while (Visibility == Visibility.Visible && _vault.IsConnected &&
                _photos.FirstOrDefault(photo => photo.DatedAt is null && photo.ContentId.Length > 0 &&
                    !_lookedInto.Contains(PhotoPreviews.LookedInto(photo))) is NodeSummary photo)
            {
                if (_host is { IsViewing: true })
                {
                    // Whole pictures need the line more.
                    await Task.Delay(1000);
                    continue;
                }
                try
                {
                    if (await _vault.FindPhotoDateAsync(photo.NodeId) is null)
                    {
                        PhotoPreviews.AddWithoutDate(PhotoPreviews.LookedInto(photo));
                    }
                    else
                    {
                        found++;
                    }
                }
                catch (Exception ex) when (ex is DriveException.Network or DriveException.Server or DriveException.Unauthorized)
                {
                    break;
                }
                catch (Exception ex) when (ex is DriveException or InvalidOperationException)
                {
                    // It stays with the day it was added until the next start of the app.
                }
                _lookedInto.Add(PhotoPreviews.LookedInto(photo));
                if (found > 0 && DateTimeOffset.UtcNow - shown > ShowDatesEvery)
                {
                    await LoadAsync();
                    found = 0;
                    shown = DateTimeOffset.UtcNow;
                }
            }
        }
        finally
        {
            _findingDates = false;
        }
        if (found > 0)
        {
            await LoadAsync();
        }
    }

    internal void ShowSample(IReadOnlyList<NodeSummary> photos, bool albums, bool small)
    {
        if (small)
        {
            _settings!.PhotoSize = 110;
            SizeSlider.Value = 110;
        }
        Take(photos, PhotoTimeline.Days(photos, Today));
        if (albums)
        {
            AlbumsItem.IsSelected = true;
        }
    }

    /// <summary>Nothing of the account may stay readable behind the sign-in page.</summary>
    internal void Clear()
    {
        _photos = [];
        _days = [];
        _album = null;
        Albums = [];
        _lookedInto.Clear();
        _words = string.Empty;
        AllItem.IsSelected = true;
        StopSelecting();
        ShowChosen();
        Changed?.Invoke();
    }

    // -------------------------------------------------------------------------
    // What is shown
    // -------------------------------------------------------------------------

    /// <summary>What the page is about, before a search.</summary>
    private IEnumerable<NodeSummary> Chosen =>
        _album is not null ? _album.Photos
        : ViewBar.SelectedItem == VideosItem ? _photos.Where(PhotoTimeline.IsVideo)
        : ViewBar.SelectedItem == StarredItem ? _photos.Where(photo => photo.Starred)
        : _photos;

    private bool ShowsAlbums => ViewBar.SelectedItem == AlbumsItem && _album is null && _words.Length == 0;

    private void ShowChosen()
    {
        var words = _words;
        BackButton.Visibility = VisibleIf(_album is not null);
        AlbumMoreButton.Visibility = VisibleIf(_album is { Own: true });
        TakeOutButton.Visibility = VisibleIf(_album is { Own: true });
        ViewBar.Visibility = VisibleIf(_album is null);
        TitleText.Text = _album?.Name ?? "Photos";
        AlbumsGrid.Visibility = VisibleIf(ShowsAlbums);
        PhotosGrid.Visibility = VisibleIf(!ShowsAlbums);
        Scrubber.Visibility = VisibleIf(!ShowsAlbums);
        SizeSlider.Visibility = VisibleIf(!ShowsAlbums);
        SelectButton.Visibility = VisibleIf(!ShowsAlbums);
        if (ShowsAlbums)
        {
            ShowAlbums();
            return;
        }

        var photos = Chosen;
        if (words.Length > 0)
        {
            photos = photos.Where(photo => PhotoTimeline.Matches(photo, words));
        }
        var all = ReferenceEquals(photos, _photos);
        ShowDays(all ? _days : PhotoTimeline.Days(photos, Today), all);
        if (words.Length > 1)
        {
            _ = ShowFoundAsync(words, ++_search);
        }
    }

    private void ShowDays(IReadOnlyList<PhotoDay> days, bool withMemories)
    {
        var memories = withMemories ? PhotoTimeline.Memories(days, Today) : [];
        MemoriesList.Visibility = VisibleIf(memories.Count > 0);
        if (MemoriesList.Tag is not IReadOnlyList<string> shown || !shown.SequenceEqual(memories.Select(m => m.Photos[0].NodeId)))
        {
            MemoriesList.Tag = memories.Select(memory => memory.Photos[0].NodeId).ToList();
            MemoriesList.ItemsSource = memories
                .Select(memory => Card(memory.Title, string.Empty, memory.Photos[0], memory.Photos)).ToList();
        }

        _onlyMonths = SizeSlider.Value < OnlyMonthsBelow;
        if (!UpdateInPlace(days))
        {
            Rebuild(days);
        }
        EmptyPanel.Visibility = VisibleIf(_tiles.Count == 0 && !LoadingRing.IsActive);
        if (_tiles.Count == 0)
        {
            (EmptyTitle.Text, EmptyText.Text) = _words.Length > 0
                ? ("Nothing found", "Try other words.")
                : ViewBar.SelectedItem == VideosItem ? ("No videos yet", "Videos in your drive show up here.")
                : ViewBar.SelectedItem == StarredItem ? ("Nothing starred yet", "Star the photos you like most to find them here.")
                : ("No photos yet", "Drop some here, or let the Android app back up your phone's photos by itself.");
        }
    }

    /// <summary>A star or an album changes no place, so the list does not have to start again.</summary>
    private bool UpdateInPlace(IReadOnlyList<PhotoDay> days)
    {
        var photos = days.SelectMany(day => day.Photos).ToList();
        if (photos.Count == 0 || photos.Count != _tiles.Count ||
            PhotosGrid.Tag is not (bool onlyMonths, DateOnly today) || onlyMonths != _onlyMonths || today != Today)
        {
            return false;
        }
        for (var n = 0; n < photos.Count; n++)
        {
            var before = _tiles[n].Photo;
            if (before.NodeId != photos[n].NodeId || before.ContentId != photos[n].ContentId ||
                PhotoTimeline.DayOf(before, today) != PhotoTimeline.DayOf(photos[n], today))
            {
                return false;
            }
        }
        for (var n = 0; n < photos.Count; n++)
        {
            _tiles[n].Update(photos[n]);
            Retry(_tiles[n], photos[n]);
        }
        return true;
    }

    /// <summary>One that is on screen and got no picture, such as without a connection.</summary>
    private void Retry(WithPicture shown, NodeSummary photo)
    {
        if (_previews is not null && shown is { Wanted: true, Picture: null })
        {
            shown.Show(_previews, photo);
        }
    }

    /// <summary>The first one from <paramref name="place"/> on that stays, or else the last one before it.</summary>
    private string? Staying(int place, Func<string, bool> stays)
    {
        place = Math.Clamp(place, 0, _tiles.Count);
        return (_tiles.Skip(place).FirstOrDefault(tile => stays(tile.Photo.NodeId)) ??
            _tiles.Take(place).LastOrDefault(tile => stays(tile.Photo.NodeId)))?.Photo.NodeId;
    }

    private void Rebuild(IReadOnlyList<PhotoDay> days)
    {
        // Another album or search starts at the top. The same one stays where it is, whatever left it.
        var what = (_album?.Own, _album?.Name, ViewBar.SelectedItem, _words);
        string? anchor = null;
        if (FirstShown > 0 && what == _shownWhat)
        {
            var stay = days.SelectMany(day => day.Photos).Select(photo => photo.NodeId).ToHashSet(StringComparer.Ordinal);
            anchor = Staying(FirstShown, stay.Contains);
        }
        _shownWhat = what;
        // Whoever goes through the photos with the keyboard stays where they are.
        var focused = XamlRoot is null ? null
            : ((FocusManager.GetFocusedElement(XamlRoot) as GridViewItem)?.Content as PhotoTile)?.Photo.NodeId;
        var chosen = PhotosGrid.SelectionMode == ListViewSelectionMode.Multiple
            ? Selected.Select(tile => tile.Photo.NodeId).ToHashSet(StringComparer.Ordinal)
            : [];
        // Those of photos that were here before keep their pictures.
        var before = new Dictionary<string, PhotoTile>(StringComparer.Ordinal);
        foreach (var tile in _tiles)
        {
            before[tile.Photo.NodeId + tile.Photo.ContentId] = tile;
        }
        PhotoTile Tile(NodeSummary photo)
        {
            if (!before.Remove(photo.NodeId + photo.ContentId, out var tile))
            {
                return new PhotoTile(photo);
            }
            tile.Update(photo);
            return tile;
        }

        var today = Today;
        var groups = new List<PhotoGroup>();
        if (_onlyMonths)
        {
            groups.AddRange(days
                .GroupBy(day => new DateOnly(day.Date.Year, day.Date.Month, 1))
                .Select(month => new PhotoGroup(
                    month.Key, PhotoTimeline.MonthTitle(month.Key, today), null,
                    month.SelectMany(day => day.Photos).Select(Tile))));
        }
        else
        {
            var last = default(DateOnly);
            foreach (var day in days)
            {
                var month = new DateOnly(day.Date.Year, day.Date.Month, 1);
                groups.Add(new PhotoGroup(
                    day.Date, month != last ? PhotoTimeline.MonthTitle(month, today) : null,
                    PhotoTimeline.DayTitle(day.Date, today), day.Photos.Select(Tile)));
                last = month;
            }
        }
        _groups = groups;
        _tiles = groups.SelectMany(group => group).ToList();
        _rangeFrom = null;
        PhotosGrid.Tag = (_onlyMonths, today);
        PhotosSource.Source = _groups;
        PhotosGrid.ItemsSource = PhotosSource.View;
        PlaceYears();
        foreach (var tile in _tiles.Where(tile => chosen.Contains(tile.Photo.NodeId)))
        {
            PhotosGrid.SelectedItems.Add(tile);
        }
        if (anchor is not null && _tiles.Find(tile => tile.Photo.NodeId == anchor) is PhotoTile back)
        {
            PhotosGrid.UpdateLayout();
            PhotosGrid.ScrollIntoView(back, ScrollIntoViewAlignment.Leading);
        }
        FitTiles();
        if (focused is not null && _tiles.Find(tile => tile.Photo.NodeId == focused) is PhotoTile same)
        {
            PhotosGrid.UpdateLayout();
            // One that has been scrolled away would come back on screen with it.
            if (PhotosGrid.ItemsPanelRoot is ItemsWrapGrid panel && _tiles.IndexOf(same) is var place &&
                place >= panel.FirstVisibleIndex && place <= panel.LastVisibleIndex)
            {
                (PhotosGrid.ContainerFromItem(same) as Control)?.Focus(FocusState.Programmatic);
            }
        }
    }

    private PhotoCard Card(string title, string detail, NodeSummary cover, IReadOnlyList<NodeSummary> photos, PhotoAlbum? album = null)
    {
        var card = new PhotoCard(title, detail, cover, photos, album);
        if (_previews is not null)
        {
            card.Show(_previews, cover);
        }
        return card;
    }

    private void ShowAlbums()
    {
        var now = string.Join('\n', Albums.Select(album => $"{album.Own} {album.Name} {album.Photos.Count} {album.Cover.NodeId}"));
        EmptyPanel.Visibility = VisibleIf(Albums.Count == 0 && !LoadingRing.IsActive);
        (EmptyTitle.Text, EmptyText.Text) = ("No albums yet", "Select photos and choose \"Add to album\" to make one.");
        if (now == _albumsShown && AlbumsGrid.ItemsSource is not null)
        {
            // The list stays where it is scrolled to.
            foreach (var card in AlbumsGrid.Items.OfType<PhotoCard>())
            {
                card.Take(Albums.First(album => album.Name == card.Album!.Name && album.Own == card.Album.Own));
                Retry(card, card.Cover);
            }
            return;
        }
        _albumsShown = now;
        PhotoCard Of(PhotoAlbum album) => Card(
            album.Name, album.Photos.Count == 1 ? "1 item" : $"{album.Photos.Count:N0} items", album.Cover, album.Photos, album);
        AlbumsSource.Source = new List<CardGroup>
        {
            new("Your albums", Albums.Where(album => album.Own).Select(Of)),
            new("Found by the app", Albums.Where(album => !album.Own).Select(Of)),
        };
        AlbumsGrid.ItemsSource = AlbumsSource.View;
    }

    /// <summary>Photos that show what the words say, below those that have them in the name.</summary>
    private async Task ShowFoundAsync(string words, int search)
    {
        if (_find is null)
        {
            return;
        }
        await Task.Delay(300);
        if (search != _search)
        {
            return;
        }
        IReadOnlyList<string> ids;
        try
        {
            ids = await _find(words);
        }
        catch (Exception ex) when (ex is DriveException or InvalidOperationException)
        {
            return;
        }
        if (search != _search || ids.Count == 0)
        {
            return;
        }
        var found = ids.ToHashSet(StringComparer.Ordinal);
        var photos = Chosen.Where(photo => found.Contains(photo.NodeId) || PhotoTimeline.Matches(photo, words));
        ShowDays(PhotoTimeline.Days(photos, Today), false);
    }

    private static Visibility VisibleIf(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

    private void OnViewChanged(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        if (_host is null)
        {
            return;
        }
        StopSelecting();
        ShowChosen();
    }

    /// <summary>Shows only photos that have these words in their name or an album, or that show them.</summary>
    internal void Search(string words)
    {
        if (words != _words)
        {
            _words = words;
            _search++;
            ShowChosen();
        }
    }

    private void OnBackClick(object sender, RoutedEventArgs e) => CloseAlbum();

    /// <summary>False if no album was open.</summary>
    internal bool CloseAlbum()
    {
        if (_album is null)
        {
            return false;
        }
        _album = null;
        StopSelecting();
        ShowChosen();
        return true;
    }

    private void OnAlbumClick(object sender, ItemClickEventArgs e)
    {
        if ((e.ClickedItem as PhotoCard)?.Album is PhotoAlbum album)
        {
            _album = album;
            ShowChosen();
            PhotosGrid.Focus(FocusState.Programmatic);
        }
    }

    private void OnMemoryClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is PhotoCard memory)
        {
            _host?.ShowPhotos(memory.Photos, memory.Photos[0]);
        }
    }

    private void OnContainerContentChanging(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.Item is not PhotoTile tile || _previews is null)
        {
            return;
        }
        if (args.InRecycleQueue)
        {
            tile.Rest();
        }
        else
        {
            tile.Show(_previews, tile.Photo);
        }
    }

    // -------------------------------------------------------------------------
    // Size and place
    // -------------------------------------------------------------------------

    /// <summary>As close to the chosen size as fills the width.</summary>
    private void FitTiles()
    {
        if (PhotosGrid.ItemsPanelRoot is not ItemsWrapGrid panel)
        {
            return;
        }
        var width = PhotosGrid.ActualWidth - PhotosGrid.Padding.Left - PhotosGrid.Padding.Right;
        if (width <= 0)
        {
            return;
        }
        var columns = Math.Max(1, Math.Round(width / SizeSlider.Value));
        var size = Math.Floor(width / columns * 4) / 4;
        if (panel.ItemWidth != size)
        {
            panel.ItemWidth = panel.ItemHeight = size;
        }
    }

    /// <summary>In a narrow window the tools get a line of their own, and at last lose their words.</summary>
    private void OnHeaderSizeChanged(object sender, SizeChangedEventArgs e)
    {
        if (e.PreviousSize.Width != e.NewSize.Width)
        {
            PlaceTools();
        }
    }

    private void OnTitleSizeChanged(object sender, SizeChangedEventArgs e) => PlaceTools();

    private void PlaceTools()
    {
        var width = Header.ActualWidth;
        // The name of an album can be long.
        var forSelection = TitleText.ActualWidth + (_album is null ? 0 : BackButton.ActualWidth + 24) +
            RoomForSelection + (_album is { Own: true } ? RoomForTakeOut : 0);
        foreach (var tools in new[] { PageTools, SelectionTools })
        {
            var row = width < (tools == PageTools ? RoomForOneLine : forSelection) ? 1 : 0;
            Grid.SetRow(tools, row);
            Grid.SetColumn(tools, row == 1 ? 0 : tools == PageTools ? 3 : 2);
            Grid.SetColumnSpan(tools, row == 1 ? 4 : tools == PageTools ? 1 : 2);
        }
        foreach (var content in SelectionTools.Children.OfType<Button>().Select(button => button.Content).OfType<StackPanel>())
        {
            content.Children[1].Visibility = VisibleIf(width >= RoomForWords);
        }
    }

    private void OnGridSizeChanged(object sender, SizeChangedEventArgs e)
    {
        AttachScrolling();
        FitTiles();
    }

    private void OnSizeChanged(object sender, Microsoft.UI.Xaml.Controls.Primitives.RangeBaseValueChangedEventArgs e)
    {
        if (_settings is null || _host is null)
        {
            return;
        }
        if (_vault is { IsConnected: true })
        {
            _settings.PhotoSize = e.NewValue;
            AppSettingsService.Save(_settings);
        }
        FitTiles();
        if (_onlyMonths != e.NewValue < OnlyMonthsBelow)
        {
            ShowChosen();
        }
    }

    private void OnGridWheel(object sender, PointerRoutedEventArgs e)
    {
        if (e.KeyModifiers.HasFlag(VirtualKeyModifiers.Control))
        {
            SizeSlider.Value += 20 * Math.Sign(e.GetCurrentPoint(PhotosGrid).Properties.MouseWheelDelta);
            e.Handled = true;
        }
    }

    private int FirstShown => PhotosGrid.ItemsPanelRoot is ItemsWrapGrid panel ? panel.FirstVisibleIndex : 0;

    /// <summary>The list has none before it is on screen for the first time.</summary>
    private void AttachScrolling()
    {
        if (_scroller is null && FindScroller(PhotosGrid) is ScrollViewer scroller)
        {
            _scroller = scroller;
            _scroller.ViewChanged += OnScrolled;
        }
    }

    private void OnScrolled(object? sender, ScrollViewerViewChangedEventArgs e) => MarkPlace();

    private static ScrollViewer? FindScroller(DependencyObject from)
    {
        for (var n = 0; n < VisualTreeHelper.GetChildrenCount(from); n++)
        {
            var child = VisualTreeHelper.GetChild(from, n);
            if ((child as ScrollViewer ?? FindScroller(child)) is ScrollViewer found)
            {
                return found;
            }
        }
        return null;
    }

    private void MarkPlace()
    {
        if (_tiles.Count > 0 && !_scrubbing)
        {
            var place = Math.Clamp((double)FirstShown / _tiles.Count, 0, 1) * (Scrubber.ActualHeight - PlaceMark.Height);
            PlaceMark.Margin = new Thickness(0, Math.Max(0, place), 0, 0);
        }
    }

    private void OnScrubberSizeChanged(object sender, SizeChangedEventArgs e) => PlaceYears();

    /// <summary>Each year where its photos begin, if there is room for it.</summary>
    private void PlaceYears()
    {
        YearsCanvas.Children.Clear();
        Scrubber.Opacity = _tiles.Count > 60 ? 1 : 0;
        Scrubber.IsHitTestVisible = _tiles.Count > 60;
        if (_tiles.Count <= 60 || Scrubber.ActualHeight <= 0)
        {
            return;
        }
        var (at, year, free) = (0, 0, 0.0);
        foreach (var group in _groups)
        {
            var place = Scrubber.ActualHeight * at / _tiles.Count;
            if (group.Date.Year != year && place >= free && place < Scrubber.ActualHeight - 14)
            {
                var text = new TextBlock
                {
                    Text = group.Date.Year.ToString(System.Globalization.CultureInfo.CurrentCulture),
                    FontSize = 12,
                    Width = 44,
                    TextAlignment = TextAlignment.Right,
                    Foreground = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"],
                };
                Canvas.SetTop(text, place);
                YearsCanvas.Children.Add(text);
                free = place + 20;
            }
            year = group.Date.Year;
            at += group.Count;
        }
        MarkPlace();
    }

    private void OnScrubberPressed(object sender, PointerRoutedEventArgs e)
    {
        _scrubbing = Scrubber.CapturePointer(e.Pointer);
        OnScrubberPointer(sender, e);
    }

    private void OnScrubberReleased(object sender, PointerRoutedEventArgs e) => Scrubber.ReleasePointerCapture(e.Pointer);

    private void OnScrubberLeft(object sender, PointerRoutedEventArgs e)
    {
        if (_scrubbing && e.Pointer.IsInContact && Scrubber.PointerCaptures is { Count: > 0 })
        {
            return;
        }
        _scrubbing = false;
        MonthBubble.Visibility = Visibility.Collapsed;
        MarkPlace();
    }

    private void OnScrubberPointer(object sender, PointerRoutedEventArgs e)
    {
        if (_tiles.Count == 0 || Scrubber.ActualHeight <= 0)
        {
            return;
        }
        var y = Math.Clamp(e.GetCurrentPoint(Scrubber).Position.Y, 0, Scrubber.ActualHeight);
        var index = Math.Min(_tiles.Count - 1, (int)(y / Scrubber.ActualHeight * _tiles.Count));
        MonthBubbleText.Text = PhotoTimeline.DayOf(_tiles[index].Photo, Today)
            .ToString("MMMM yyyy", System.Globalization.CultureInfo.CurrentCulture);
        MonthBubble.Margin = new Thickness(-120, Math.Clamp(y - 18, 0, Math.Max(0, Scrubber.ActualHeight - 40)), 12, 0);
        MonthBubble.Visibility = Visibility.Visible;
        if (_scrubbing)
        {
            PlaceMark.Margin = new Thickness(0, Math.Max(0, y - 2), 0, 0);
            PhotosGrid.ScrollIntoView(_tiles[index], ScrollIntoViewAlignment.Leading);
        }
    }

    /// <summary>The photo that was looked at last, so that closing it does not lose the place.</summary>
    internal void GoTo(NodeSummary photo)
    {
        var index = _tiles.FindIndex(tile => tile.Photo.NodeId == photo.NodeId);
        if (index < 0 || ShowsAlbums)
        {
            return;
        }
        if (PhotosGrid.ItemsPanelRoot is ItemsWrapGrid panel && (index < panel.FirstVisibleIndex || index > panel.LastVisibleIndex))
        {
            PhotosGrid.ScrollIntoView(_tiles[index]);
            PhotosGrid.UpdateLayout();
        }
        (PhotosGrid.ContainerFromItem(_tiles[index]) as Control)?.Focus(FocusState.Programmatic);
    }

    // -------------------------------------------------------------------------
    // Choosing
    // -------------------------------------------------------------------------

    private IEnumerable<PhotoTile> Selected => PhotosGrid.SelectedItems.OfType<PhotoTile>();

    private List<NodeSummary> SelectedPhotos => Selected.Select(tile => tile.Photo).ToList();

    private static bool IsDown(VirtualKey key) =>
        InputKeyboardSource.GetKeyStateForCurrentThread(key).HasFlag(CoreVirtualKeyStates.Down);

    private void OnPhotoClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is not PhotoTile tile)
        {
            return;
        }
        if (PhotosGrid.SelectionMode == ListViewSelectionMode.Multiple)
        {
            if (IsDown(VirtualKey.Shift) && _rangeFrom is not null)
            {
                var (from, to) = (_tiles.IndexOf(_rangeFrom), _tiles.IndexOf(tile));
                var (first, last) = (Math.Min(from, to), Math.Max(from, to));
                if (first >= 0)
                {
                    // After the click itself, which would take the last one out again.
                    DispatcherQueue.TryEnqueue(() => PhotosGrid.SelectRange(new(first, (uint)(last - first + 1))));
                }
            }
            _rangeFrom = tile;
        }
        else if (IsDown(VirtualKey.Control) || IsDown(VirtualKey.Shift))
        {
            StartSelecting(tile);
        }
        else
        {
            _host?.ShowPhotos(_tiles.Select(shown => shown.Photo).ToList(), tile.Photo);
        }
    }

    private void StartSelecting(PhotoTile? first)
    {
        PhotosGrid.SelectionMode = ListViewSelectionMode.Multiple;
        if (first is not null)
        {
            PhotosGrid.SelectedItems.Add(first);
        }
        _rangeFrom = first;
        ShowSelection();
    }

    /// <summary>False if nothing was being selected.</summary>
    internal bool StopSelecting()
    {
        if (PhotosGrid.SelectionMode == ListViewSelectionMode.None)
        {
            return false;
        }
        PhotosGrid.SelectedItems.Clear();
        PhotosGrid.SelectionMode = ListViewSelectionMode.None;
        ShowSelection();
        return true;
    }

    private void ShowSelection()
    {
        var selecting = PhotosGrid.SelectionMode == ListViewSelectionMode.Multiple;
        var count = PhotosGrid.SelectedItems.Count;
        PageTools.Visibility = VisibleIf(!selecting);
        ViewBar.Visibility = VisibleIf(!selecting && _album is null);
        SelectionTools.Visibility = VisibleIf(selecting);
        SelectedText.Text = count == 0 ? "Choose photos" : $"{count:N0} selected";
        foreach (var button in SelectionTools.Children.OfType<Button>().Where(button => button.Content is StackPanel))
        {
            button.IsEnabled = count > 0;
        }
        StarSelectedText.Text = count > 0 && Selected.All(tile => tile.Photo.Starred) ? "Remove star" : "Star";
    }

    private void OnSelectionChanged(object sender, SelectionChangedEventArgs e) => ShowSelection();

    private void OnSelectClick(object sender, RoutedEventArgs e) => StartSelecting(null);

    private void OnDoneClick(object sender, RoutedEventArgs e) => StopSelecting();

    private async void OnGridKeyDown(object sender, KeyRoutedEventArgs e)
    {
        var at = (e.OriginalSource as FrameworkElement)?.DataContext as PhotoTile ??
            (e.OriginalSource as ContentControl)?.Content as PhotoTile;
        switch (e.Key)
        {
            case VirtualKey.Escape:
                e.Handled = StopSelecting() || CloseAlbum();
                break;
            case VirtualKey.A when IsDown(VirtualKey.Control):
                e.Handled = true;
                StartSelecting(null);
                PhotosGrid.SelectAll();
                break;
            case VirtualKey.Delete:
                e.Handled = true;
                if (e.KeyStatus.WasKeyDown)
                {
                    // Held down, it must not go on with the next ones.
                    break;
                }
                var photos = SelectedPhotos.Count > 0 ? SelectedPhotos : at is null ? [] : [at.Photo];
                await TrashAsync(photos);
                break;
        }
    }

    private void OnContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        if (((e.OriginalSource as FrameworkElement)?.DataContext ?? (e.OriginalSource as ContentControl)?.Content) is not PhotoTile tile)
        {
            return;
        }
        var photos = Selected.Contains(tile) ? SelectedPhotos : [tile.Photo];
        var one = photos.Count == 1;
        var menu = new MenuFlyout();
        void Add(string text, string glyph, Action work)
        {
            var item = new MenuFlyoutItem { Text = text, Icon = new FontIcon { Glyph = glyph } };
            item.Click += (_, _) => work();
            menu.Items.Add(item);
        }
        if (one)
        {
            Add("Open", "\uE8A7", () => _host?.ShowPhotos(_tiles.Select(shown => shown.Photo).ToList(), tile.Photo));
        }
        if (PhotosGrid.SelectionMode == ListViewSelectionMode.None)
        {
            Add("Select", "\uE762", () => StartSelecting(tile));
        }
        menu.Items.Add(new MenuFlyoutSeparator());
        var starred = photos.All(photo => photo.Starred);
        Add(starred ? "Remove star" : "Star", starred ? "\uE735" : "\uE734", () => _ = StarAsync(photos, !starred));
        Add("Add to album", "\uE7AA", () => _ = AddToAlbumAsync(photos));
        if (_album is { Own: true } album)
        {
            Add("Take out of this album", "\uE711", () => _ = TakeOutAsync(photos, album.Name));
        }
        if (one)
        {
            Add("Change the date", "\uE787", () => _ = ChangeDateAsync(tile.Photo));
        }
        menu.Items.Add(new MenuFlyoutSeparator());
        Add("Save a copy", "\uE896", () => _ = _host?.SaveCopiesAsync(photos));
        if (one)
        {
            Add("Share a link", "\uE71B", () => _ = _host?.ShareLinkAsync(tile.Photo));
            Add("Show in My Drive", "\uE8B7", () => _host?.ShowInDrive(tile.Photo));
        }
        menu.Items.Add(new MenuFlyoutSeparator());
        Add("Delete", "\uE74D", () => _ = TrashAsync(photos));
        if (e.TryGetPosition(PhotosGrid, out var point))
        {
            menu.ShowAt(PhotosGrid, point);
        }
        else
        {
            menu.ShowAt((FrameworkElement)e.OriginalSource);
        }
        e.Handled = true;
    }

    // -------------------------------------------------------------------------
    // Changes, for the viewer as well
    // -------------------------------------------------------------------------

    private static string Count(int photos) => photos == 1 ? "1 photo" : $"{photos:N0} photos";

    private async Task<bool> ChangeAsync(string problem, Func<Task> work)
    {
        var worked = true;
        try
        {
            await work();
        }
        catch (Exception ex)
        {
            worked = false;
            _host?.Failed(problem, ex);
        }
        await LoadAsync();
        return worked;
    }

    internal Task StarAsync(IReadOnlyList<NodeSummary> photos, bool starred) => ChangeAsync(
        "Could not change every star", () => _vault!.SetStarredAsync(photos.Select(photo => photo.NodeId), starred));

    internal async Task AddToAlbumAsync(IReadOnlyList<NodeSummary> photos)
    {
        if (photos.Count == 0 || await AlbumDialog.AskAsync(XamlRoot, Albums) is not string album)
        {
            return;
        }
        if (await ChangeAsync(
            "Could not add every photo", () => _vault!.ChangeAlbumsAsync(photos.Select(photo => photo.NodeId), [album], [])))
        {
            StopSelecting();
            _host?.Tell($"Added {Count(photos.Count)} to {album}");
        }
    }

    internal async Task TakeOutAsync(IReadOnlyList<NodeSummary> photos, string album)
    {
        if (await ChangeAsync(
            "Could not take out every photo", () => _vault!.ChangeAlbumsAsync(photos.Select(photo => photo.NodeId), [], [album])))
        {
            StopSelecting();
            _host?.Tell($"Took {Count(photos.Count)} out of {album}");
        }
    }

    internal async Task TrashAsync(IReadOnlyList<NodeSummary> photos)
    {
        if (photos.Count == 0 || _host is null)
        {
            return;
        }
        // No question first: everything can be brought back from the trash. Gone from the page at once.
        var session = _vault?.SessionToken;
        var ids = photos.Select(photo => photo.NodeId).ToHashSet(StringComparer.Ordinal);
        var next = Staying(_tiles.FindLastIndex(tile => ids.Contains(tile.Photo.NodeId)), id => !ids.Contains(id));
        StopSelecting();
        _leaving.UnionWith(ids);
        Take(_photos, _days);
        if (Visibility == Visibility.Visible && !_host.IsViewing && _tiles.Find(tile => tile.Photo.NodeId == next) is PhotoTile focused)
        {
            PhotosGrid.UpdateLayout();
            (PhotosGrid.ContainerFromItem(focused) as Control)?.Focus(FocusState.Programmatic);
        }
        IReadOnlyCollection<string> moved = [];
        try
        {
            moved = await _host.TrashAsync(photos);
        }
        finally
        {
            _leaving.ExceptWith(ids);
        }
        if (_vault is null || !_vault.IsConnected || _vault.SessionToken != session)
        {
            return;
        }
        // Those that could not be deleted are still there, and shown again.
        var back = photos.Where(photo => !moved.Contains(photo.NodeId) && !_byId.ContainsKey(photo.NodeId)).ToList();
        if (back.Count > 0)
        {
            var all = _photos.Concat(back).ToList();
            Take(all, PhotoTimeline.Days(all, Today));
        }
        if (moved.Count > 0)
        {
            await LoadAsync();
        }
    }

    internal async Task ChangeDateAsync(NodeSummary photo)
    {
        var taken = PhotoTimeline.Taken(photo) ?? DateTimeOffset.FromUnixTimeSeconds(photo.AddedAt).LocalDateTime;
        var day = new CalendarDatePicker { Header = "Day", Date = new DateTimeOffset(DateTime.SpecifyKind(taken.Date.AddHours(12), DateTimeKind.Local)), HorizontalAlignment = HorizontalAlignment.Stretch };
        var time = new TimePicker { Header = "Time", Time = new TimeSpan(taken.Hour, taken.Minute, 0), HorizontalAlignment = HorizontalAlignment.Stretch };
        var panel = new StackPanel { Spacing = 12, MinWidth = 320 };
        panel.Children.Add(day);
        panel.Children.Add(time);
        var dialog = new ContentDialog
        {
            Title = "When was this taken?",
            Content = panel,
            PrimaryButtonText = "Save",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = XamlRoot,
        };
        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary || day.Date is not DateTimeOffset chosen)
        {
            return;
        }
        var at = (long)(DateTime.SpecifyKind(chosen.LocalDateTime.Date + time.Time, DateTimeKind.Utc) - DateTime.UnixEpoch).TotalSeconds;
        await ChangeAsync("Could not change the date", () => _vault!.SetPhotoDateAsync(photo.NodeId, at));
    }

    private async void OnAddToAlbumClick(object sender, RoutedEventArgs e) => await AddToAlbumAsync(SelectedPhotos);

    private async void OnTakeOutClick(object sender, RoutedEventArgs e)
    {
        if (_album is { Own: true } album)
        {
            await TakeOutAsync(SelectedPhotos, album.Name);
        }
    }

    private async void OnStarSelectedClick(object sender, RoutedEventArgs e)
    {
        var photos = SelectedPhotos;
        await StarAsync(photos, !photos.All(photo => photo.Starred));
        StopSelecting();
    }

    private async void OnSaveSelectedClick(object sender, RoutedEventArgs e)
    {
        if (_host is not null)
        {
            await _host.SaveCopiesAsync(SelectedPhotos);
            StopSelecting();
        }
    }

    private async void OnDeleteSelectedClick(object sender, RoutedEventArgs e) => await TrashAsync(SelectedPhotos);

    private async void OnRenameAlbumClick(object sender, RoutedEventArgs e)
    {
        if (_album is not { Own: true } album ||
            await AlbumDialog.AskNameAsync(XamlRoot, "Rename album", "Rename", album.Name) is not string typed)
        {
            return;
        }
        // As it is stored.
        var name = string.Join(' ', typed.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        if (name.Length == 0 || name == album.Name)
        {
            return;
        }
        if (Albums.Any(other => other.Own && other.Name == name))
        {
            // Nobody could tell them apart again.
            _host?.Tell("There is an album with this name already", "Choose another name.");
            return;
        }
        // To the new name at once, for which there are no photos until the list is there again.
        _album = album with { Name = name };
        await ChangeAsync(
            "Could not rename all of the album",
            () => _vault!.ChangeAlbumsAsync(album.Photos.Select(photo => photo.NodeId), [name], [album.Name]));
    }

    private async void OnDeleteAlbumClick(object sender, RoutedEventArgs e)
    {
        if (_album is not { Own: true } album)
        {
            return;
        }
        var dialog = new ContentDialog
        {
            Title = "Delete this album?",
            Content = $"The photos in \"{album.Name}\" stay in your drive.",
            PrimaryButtonText = "Delete",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
        };
        if (await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary)
        {
            _album = null;
            await ChangeAsync(
                "Could not delete all of the album",
                () => _vault!.ChangeAlbumsAsync(album.Photos.Select(photo => photo.NodeId), [], [album.Name]));
        }
    }
}
