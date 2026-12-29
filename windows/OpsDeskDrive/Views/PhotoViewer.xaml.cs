using System.Globalization;
using System.Security.Cryptography;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Windows.Graphics.Imaging;
using Windows.Media.Core;
using Windows.Media.Playback;
using Windows.System;
using Windows.UI.Core;

namespace OpsDeskDrive.Views;

/// <summary>One photo or video in the whole window, with the others of its list to go through.</summary>
public sealed partial class PhotoViewer : UserControl
{
    private const ulong LargestPhoto = 50UL * 1024 * 1024;
    /// <summary>Zoomed in further than this shows little more, and costs a lot of memory.</summary>
    private const int LargestShown = 6000;
    private const float DoubleTapZoom = 3;
    private static readonly TimeSpan SlideTime = TimeSpan.FromSeconds(4);
    /// <summary>Whoever holds an arrow key wants to get past these, not to see them.</summary>
    private static readonly TimeSpan PassingBy = TimeSpan.FromMilliseconds(130);

    private readonly DispatcherTimer _slides = new() { Interval = SlideTime };
    /// <summary>This one and its neighbours, so that going on needs no waiting.</summary>
    private readonly Dictionary<string, Task<BitmapImage?>> _near = new(StringComparer.Ordinal);
    private readonly SemaphoreSlim _loads = new(2, 2);
    private DateTimeOffset _lastMove;
    /// <summary>Where the mouse was pressed, and how far the picture was moved then.</summary>
    private (Windows.Foundation.Point Mouse, double X, double Y)? _dragFrom;
    /// <summary>Where the picture is on its way to, as it only gets there with the next frame.</summary>
    private (float Zoom, double X, double Y)? _goingTo;
    private bool _sliding;
    private DriveVaultService? _vault;
    private PhotoPreviews? _previews;
    private PhotosPage? _library;
    private IPhotoHost? _host;

    private List<PhotoTile> _tiles = [];
    private int _at = -1;
    /// <summary>Deleted here, with the place of each, for when that is undone or did not work.</summary>
    private readonly List<(PhotoTile Tile, int At)> _deleted = [];
    private int _turn;
    private bool _choosing;
    private MediaPlayerElement? _player;

    public PhotoViewer()
    {
        InitializeComponent();
        _slides.Tick += (_, _) => GoOn();
        Zoomer.ViewChanged += (_, e) => _goingTo = e.IsIntermediate ? _goingTo : null;
    }

    /// <summary>With the photo that was shown last.</summary>
    internal event Action<NodeSummary?>? Closed;

    internal bool IsOpen => Visibility == Visibility.Visible;

    private NodeSummary? Current => _tiles.ElementAtOrDefault(_at)?.Photo;

    internal void Initialize(DriveVaultService vault, PhotoPreviews previews, PhotosPage library, IPhotoHost host)
    {
        _vault = vault;
        _previews = previews;
        _library = library;
        _host = host;
        library.Changed += TakeChanges;
    }

    internal void Open(IReadOnlyList<NodeSummary> photos, NodeSummary first)
    {
        _tiles = photos.Select(photo => new PhotoTile(photo)).ToList();
        _at = Math.Max(0, _tiles.FindIndex(tile => tile.Photo.NodeId == first.NodeId));
        if (!IsOpen)
        {
            FocusManager.GotFocus += OnFocusMoved;
            FocusManager.LostFocus += OnFocusMoved;
        }
        Visibility = Visibility.Visible;
        ShowStrip();
        _ = ShowAsync();
        DispatcherQueue.TryEnqueue(() => Focus(FocusState.Programmatic));
    }

    internal void ShowSample(IReadOnlyList<NodeSummary> photos, NodeSummary first)
    {
        DetailsButton.IsChecked = true;
        DetailsPanel.Visibility = Visibility.Visible;
        Open(photos, first);
    }

    internal void Close()
    {
        if (!IsOpen)
        {
            return;
        }
        var last = Current;
        _turn++;
        StopSlides();
        StopVideo();
        WholePicture.Source = null;
        _near.Clear();
        _tiles.ForEach(tile => tile.Rest());
        _tiles = [];
        _deleted.Clear();
        _at = -1;
        Filmstrip.ItemsSource = null;
        DetailsList.Children.Clear();
        FocusManager.GotFocus -= OnFocusMoved;
        FocusManager.LostFocus -= OnFocusMoved;
        Visibility = Visibility.Collapsed;
        Closed?.Invoke(last);
    }

    /// <summary>After a change here or on another device.</summary>
    private void TakeChanges()
    {
        if (!IsOpen || _library is null)
        {
            return;
        }
        TakeBack();
        var shown = Current;
        foreach (var tile in _tiles)
        {
            if (_library.Find(tile.Photo.NodeId) is NodeSummary now && now.Version != tile.Photo.Version)
            {
                tile.Update(now);
            }
        }
        if (Current is NodeSummary photo && photo.Version != shown?.Version)
        {
            ShowTexts(photo);
            _ = ShowDetailsAsync(photo);
        }
    }

    /// <summary>Shows those again that are still in the drive after all.</summary>
    private void TakeBack()
    {
        var back = _deleted.Where(gone => _library!.Find(gone.Tile.Photo.NodeId) is not null).ToList();
        if (back.Count == 0)
        {
            return;
        }
        // The last one that went was counted without the others.
        for (var n = back.Count - 1; n >= 0; n--)
        {
            _deleted.Remove(back[n]);
            _at = Math.Min(back[n].At, _tiles.Count);
            _tiles.Insert(_at, back[n].Tile);
        }
        ShowStrip();
        _ = ShowAsync();
    }

    private void ShowStrip()
    {
        _choosing = true;
        Filmstrip.ItemsSource = null;
        Filmstrip.ItemsSource = _tiles;
        _choosing = false;
        Filmstrip.Visibility = _tiles.Count > 1 && !_sliding ? Visibility.Visible : Visibility.Collapsed;
        SlidesButton.IsEnabled = _tiles.Count > 1;
    }

    // -------------------------------------------------------------------------
    // Showing
    // -------------------------------------------------------------------------

    private async Task ShowAsync()
    {
        if (Current is not NodeSummary photo || _previews is null)
        {
            return;
        }
        var turn = ++_turn;
        // The time of a slide counts from when there is something to see.
        _slides.Stop();
        _choosing = true;
        Filmstrip.SelectedIndex = _at;
        _choosing = false;
        CentreFilmstrip();
        PreviousButton.Visibility = _at > 0 ? Visibility.Visible : Visibility.Collapsed;
        NextButton.Visibility = _at < _tiles.Count - 1 ? Visibility.Visible : Visibility.Collapsed;
        ShowTexts(photo);
        _ = ShowDetailsAsync(photo);
        StopVideo();
        MessagePanel.Visibility = Visibility.Collapsed;
        _goingTo = null;
        Zoomer.ChangeView(0, 0, 1, disableAnimation: true);
        // At once, until the whole picture is there.
        WholePicture.Source = _previews.Ready(photo);
        BusyRing.IsActive = true;
        try
        {
            if (WholePicture.Source is null && await _previews.GetAsync(photo, () => turn == _turn) is ImageSource small && turn == _turn)
            {
                WholePicture.Source ??= small;
            }
            if (turn != _turn || _previews.Sample is not null)
            {
                return;
            }
            var passing = DateTimeOffset.UtcNow - _lastMove < PassingBy;
            _lastMove = DateTimeOffset.UtcNow;
            if (passing)
            {
                await Task.Delay(PassingBy);
                if (turn != _turn)
                {
                    return;
                }
            }
            if (PhotoTimeline.IsVideo(photo))
            {
                await PlayAsync(photo, turn);
                return;
            }
            if (photo.SizeBytes > LargestPhoto)
            {
                ShowMessage("This picture is too large to show here. You can save a copy and open it with another app.", retry: false);
                return;
            }
            KeepNear();
            var picture = await WholeAsync(photo);
            if (turn != _turn)
            {
                return;
            }
            if (picture is not null)
            {
                WholePicture.Source = picture;
                LoadNeighbours();
            }
            else
            {
                ShowMessage("Windows can't open this kind of picture. You can save a copy and open it with another app.", retry: false);
            }
        }
        catch (Exception ex) when (ex is DriveException or InvalidOperationException)
        {
            if (turn == _turn)
            {
                _near.Remove(photo.NodeId);
                ShowMessage(ErrorText.FormatError(ex), retry: true);
            }
        }
        finally
        {
            if (turn == _turn)
            {
                BusyRing.IsActive = false;
                if (_sliding)
                {
                    _slides.Start();
                }
            }
        }
    }

    /// <summary>The small picture stays, so that there is something to see at least.</summary>
    private void ShowMessage(string text, bool retry)
    {
        MessageText.Text = text;
        RetryButton.Visibility = retry ? Visibility.Visible : Visibility.Collapsed;
        MessagePanel.Visibility = Visibility.Visible;
    }

    private void OnRetryClick(object sender, RoutedEventArgs e) => _ = ShowAsync();

    /// <summary>This one in the middle, with those before and after it to both sides.</summary>
    private void CentreFilmstrip() => DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
    {
        const double width = 64;
        if (_at < 0 || FindScroller(Filmstrip) is not ScrollViewer strip)
        {
            return;
        }
        Filmstrip.ScrollIntoView(_tiles[_at]);
        Filmstrip.UpdateLayout();
        strip.ChangeView(Math.Max(0, _at * width - (strip.ViewportWidth - width) / 2), null, null, disableAnimation: true);
    });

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

    private Task<BitmapImage?> WholeAsync(NodeSummary photo)
    {
        if (_near.TryGetValue(photo.NodeId, out var before) && !before.IsFaulted)
        {
            return before;
        }
        // Known before it starts, as it looks there whether it is still wanted.
        var started = new TaskCompletionSource<BitmapImage?>();
        _near[photo.NodeId] = started.Task;
        _ = Load();
        return started.Task;

        async Task Load()
        {
            try
            {
                started.SetResult(await LoadAsync(photo));
            }
            catch (Exception ex)
            {
                started.SetException(ex);
            }
        }
    }

    private List<NodeSummary> Near => new[] { _at, _at + 1, _at - 1 }
        .Select(at => _tiles.ElementAtOrDefault(at)?.Photo).OfType<NodeSummary>()
        .Where(photo => !PhotoTimeline.IsVideo(photo)).ToList();

    /// <summary>Whole pictures take a lot of memory.</summary>
    private void KeepNear()
    {
        foreach (var far in _near.Keys.Except(Near.Select(photo => photo.NodeId)).ToList())
        {
            _near.Remove(far);
        }
    }

    private void LoadNeighbours()
    {
        KeepNear();
        foreach (var photo in Near)
        {
            // A problem shows when it is its turn.
            _ = WholeAsync(photo).ContinueWith(
                loaded => _ = loaded.Exception, CancellationToken.None, TaskContinuationOptions.OnlyOnFaulted, TaskScheduler.Default);
        }
    }

    private async Task<BitmapImage?> LoadAsync(NodeSummary photo)
    {
        if (_vault is null || photo.SizeBytes > LargestPhoto)
        {
            return null;
        }
        byte[] file;
        await _loads.WaitAsync();
        try
        {
            // Passed by while it waited for its turn.
            if (!_near.ContainsKey(photo.NodeId))
            {
                return null;
            }
            file = (await _vault.PreviewFileAsync(photo.NodeId)).Data;
        }
        finally
        {
            _loads.Release();
        }
        try
        {
            using var stream = await PhotoPreviews.StreamOfAsync(file);
            var decoder = await BitmapDecoder.CreateAsync(stream);
            stream.Seek(0);
            var picture = new BitmapImage();
            if (Math.Max(decoder.PixelWidth, decoder.PixelHeight) > LargestShown)
            {
                if (decoder.OrientedPixelWidth >= decoder.OrientedPixelHeight)
                {
                    picture.DecodePixelWidth = LargestShown;
                }
                else
                {
                    picture.DecodePixelHeight = LargestShown;
                }
            }
            await picture.SetSourceAsync(stream);
            return picture;
        }
        catch (Exception ex) when (PhotoPreviews.IsUnreadable(ex))
        {
            return null;
        }
        finally
        {
            CryptographicOperations.ZeroMemory(file);
        }
    }

    private async Task PlayAsync(NodeSummary video, int turn)
    {
        var stream = await _vault!.OpenStreamAsync(video.NodeId);
        if (turn != _turn)
        {
            stream.Dispose();
            return;
        }
        if (_player is null)
        {
            _player = new MediaPlayerElement
            {
                AreTransportControlsEnabled = true,
                TransportControls = new MediaTransportControls
                {
                    IsPlaybackRateButtonVisible = true,
                    IsPlaybackRateEnabled = true,
                    IsSkipBackwardButtonVisible = true,
                    IsSkipBackwardEnabled = true,
                    IsSkipForwardButtonVisible = true,
                    IsSkipForwardEnabled = true,
                    IsRepeatButtonVisible = true,
                    IsRepeatEnabled = true,
                    IsZoomButtonVisible = false,
                },
            };
            _player.SetMediaPlayer(new MediaPlayer { AutoPlay = true });
            _player.MediaPlayer.MediaFailed += (_, _) => DispatcherQueue.TryEnqueue(() =>
            {
                if (PlayerHost.Visibility == Visibility.Visible)
                {
                    StopVideo();
                    BusyRing.IsActive = false;
                    ShowMessage("Windows can't play this kind of video. You can save a copy and open it with another app.", retry: true);
                }
            });
            _player.MediaPlayer.MediaOpened += (_, _) => DispatcherQueue.TryEnqueue(() => BusyRing.IsActive = false);
            _player.MediaPlayer.MediaEnded += (_, _) => DispatcherQueue.TryEnqueue(() =>
            {
                if (_sliding)
                {
                    GoOn();
                }
            });
            PlayerHost.Children.Add(_player);
        }
        PlayerHost.Visibility = Visibility.Visible;
        _player.MediaPlayer.Source = MediaSource.CreateFromStream(stream.AsRandomAccessStream(), video.MimeType);
    }

    private void StopVideo()
    {
        PlayerHost.Visibility = Visibility.Collapsed;
        if (_player?.MediaPlayer is MediaPlayer player && player.Source is IDisposable source)
        {
            player.Pause();
            player.Source = null;
            // Letting go waits for a read that is still under way, which can take as long as the network does.
            _ = Task.Run(source.Dispose);
        }
    }

    private void ShowTexts(NodeSummary photo)
    {
        var taken = PhotoTimeline.Taken(photo);
        TitleText.Text = taken?.ToString("D", CultureInfo.CurrentCulture) ?? photo.Name;
        SubtitleText.Text = taken is null ? "No date" : $"{taken:t}  ·  {photo.Name}";
        StarIcon.Glyph = photo.Starred ? "\uE735" : "\uE734";
        AutomationProperties.SetName(StarButton, photo.Starred ? "Remove star" : "Star");
        AutomationProperties.SetName(this, photo.Name);
    }

    private async Task ShowDetailsAsync(NodeSummary photo)
    {
        if (DetailsPanel.Visibility != Visibility.Visible || _vault is null)
        {
            return;
        }
        var turn = _turn;
        FillDetails(photo, null);
        if (_previews?.Sample is not null)
        {
            FillDetails(photo, new(photo.TakenAt, "Pixel 11 Pro", 1.0 / 240, 1.7, 64, 6.9, 41.8902, 12.4922));
            return;
        }
        try
        {
            var found = await _vault.PhotoDetailsAsync(photo.NodeId);
            if (turn == _turn && Current?.NodeId == photo.NodeId)
            {
                FillDetails(Current, found);
            }
        }
        catch (Exception ex) when (ex is DriveException or InvalidOperationException)
        {
            // What is known without the file stays.
        }
    }

    private void FillDetails(NodeSummary photo, PhotoDetails? found)
    {
        DetailsList.Children.Clear();
        var taken = PhotoTimeline.Taken(photo);
        AddDetail(
            "\uE787", taken?.ToString("D", CultureInfo.CurrentCulture) ?? "No date",
            taken?.ToString("t", CultureInfo.CurrentCulture) ??
                $"Added on {DateTimeOffset.FromUnixTimeSeconds(photo.AddedAt).LocalDateTime:D}",
            "Change", () => _ = _library?.ChangeDateAsync(photo));
        if (found is not null)
        {
            var settings = PhotoTimeline.Settings(found);
            if (found.Camera is not null || settings.Length > 0)
            {
                AddDetail("\uE722", found.Camera ?? "Camera", settings);
            }
            if (found is { Latitude: double north, Longitude: double east })
            {
                var place = string.Create(CultureInfo.InvariantCulture, $"{north:0.00000},{east:0.00000}");
                // Only a click tells the map of the place.
                AddDetail("\uE707", "Where it was taken", place.Replace(",", ", "), "Map", () =>
                    _ = Launcher.LaunchUriAsync(new Uri($"https://www.openstreetmap.org/?mlat={place.Split(',')[0]}&mlon={place.Split(',')[1]}&zoom=15")));
            }
        }
        AddDetail("\uE8A5", photo.Name, PresentationFormat.FormatBytes(photo.SizeBytes));
        var folder = photo.Path.Trim('/');
        folder = folder.Contains('/') ? folder[..folder.LastIndexOf('/')] : "My Drive";
        AddDetail("\uE8B7", folder, "Folder", "Show", () =>
        {
            Close();
            _host?.ShowInDrive(photo);
        });
        foreach (var album in photo.Albums)
        {
            AddDetail("\uE7AA", album, "Album", "Take out", () => _ = _library?.TakeOutAsync([photo], album));
        }
    }

    private void AddDetail(string glyph, string title, string text, string? action = null, Action? work = null)
    {
        var row = new Grid { ColumnSpacing = 14 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        row.Children.Add(new FontIcon { Glyph = glyph, FontSize = 16, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(0, 2, 0, 0) });
        var texts = new StackPanel { Spacing = 2 };
        texts.Children.Add(new TextBlock { Text = title, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true });
        if (text.Length > 0)
        {
            texts.Children.Add(new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap, Opacity = 0.7, FontSize = 12, IsTextSelectionEnabled = true });
        }
        Grid.SetColumn(texts, 1);
        row.Children.Add(texts);
        if (action is not null && work is not null)
        {
            var button = new HyperlinkButton { Content = action, Padding = new Thickness(6, 2, 6, 2), VerticalAlignment = VerticalAlignment.Top };
            button.Click += (_, _) => work();
            Grid.SetColumn(button, 2);
            row.Children.Add(button);
        }
        DetailsList.Children.Add(row);
    }

    // -------------------------------------------------------------------------
    // Going on, zooming, keys
    // -------------------------------------------------------------------------

    private void Go(int by)
    {
        var to = Math.Clamp(_at + by, 0, _tiles.Count - 1);
        if (to != _at)
        {
            _at = to;
            _ = ShowAsync();
        }
    }

    private void GoOn()
    {
        // A video goes on to the next by itself when it ends.
        if (Current is NodeSummary now && PhotoTimeline.IsVideo(now) && PlayerHost.Visibility == Visibility.Visible &&
            _player?.MediaPlayer.PlaybackSession.PlaybackState is MediaPlaybackState.Playing or MediaPlaybackState.Opening or MediaPlaybackState.Buffering)
        {
            return;
        }
        if (_at >= _tiles.Count - 1)
        {
            StopSlides();
        }
        else
        {
            Go(1);
        }
    }

    private void StartSlides()
    {
        _sliding = true;
        if (!BusyRing.IsActive)
        {
            _slides.Start();
        }
        _host?.ShowFullScreen(true);
        TopBar.Visibility = Visibility.Collapsed;
        Filmstrip.Visibility = Visibility.Collapsed;
        DetailsPanel.Visibility = Visibility.Collapsed;
        DetailsButton.IsChecked = false;
    }

    private void StopSlides()
    {
        if (_sliding)
        {
            _host?.ShowFullScreen(false);
        }
        _sliding = false;
        _slides.Stop();
        TopBar.Visibility = Visibility.Visible;
        Filmstrip.Visibility = _tiles.Count > 1 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnStageSizeChanged(object sender, SizeChangedEventArgs e)
    {
        PictureFrame.Width = e.NewSize.Width;
        PictureFrame.Height = e.NewSize.Height;
    }

    private void ZoomTo(float zoom, Windows.Foundation.Point about, bool animate = true)
    {
        zoom = Math.Clamp(zoom, Zoomer.MinZoomFactor, Zoomer.MaxZoomFactor);
        // Several steps of a wheel can come before the picture has moved at all.
        var (from, x, y) = _goingTo ?? (Zoomer.ZoomFactor, Zoomer.HorizontalOffset, Zoomer.VerticalOffset);
        var by = zoom / from;
        x = Math.Clamp((x + about.X) * by - about.X, 0, Math.Max(0, Zoomer.ActualWidth * (zoom - 1)));
        y = Math.Clamp((y + about.Y) * by - about.Y, 0, Math.Max(0, Zoomer.ActualHeight * (zoom - 1)));
        _goingTo = Zoomer.ChangeView(x, y, zoom, !animate) ? (zoom, x, y) : null;
    }

    /// <summary>The size that the picture has, or will have in a moment.</summary>
    private float ZoomNow => _goingTo?.Zoom ?? Zoomer.ZoomFactor;

    private void OnDoubleTapped(object sender, DoubleTappedRoutedEventArgs e) =>
        ZoomTo(Zoomer.ZoomFactor > 1.01f ? 1 : DoubleTapZoom, e.GetPosition(Zoomer));

    /// <summary>With the mouse, a picture that is zoomed in is moved by dragging it.</summary>
    private void OnPicturePressed(object sender, PointerRoutedEventArgs e)
    {
        var point = e.GetCurrentPoint(Zoomer);
        if (Zoomer.ZoomFactor > 1.01f && e.Pointer.PointerDeviceType == PointerDeviceType.Mouse &&
            point.Properties.IsLeftButtonPressed && PictureFrame.CapturePointer(e.Pointer))
        {
            _dragFrom = (point.Position, Zoomer.HorizontalOffset, Zoomer.VerticalOffset);
        }
    }

    private void OnPictureMoved(object sender, PointerRoutedEventArgs e)
    {
        if (_dragFrom is not { } from)
        {
            return;
        }
        var to = e.GetCurrentPoint(Zoomer).Position;
        Zoomer.ChangeView(from.X + from.Mouse.X - to.X, from.Y + from.Mouse.Y - to.Y, null, disableAnimation: true);
        e.Handled = true;
    }

    private void OnPictureReleased(object sender, PointerRoutedEventArgs e)
    {
        _dragFrom = null;
        PictureFrame.ReleasePointerCapture(e.Pointer);
    }

    /// <summary>So that the keys work again after a button outside, such as Undo.</summary>
    internal void TakeFocus()
    {
        if (IsOpen && !DialogForm.IsOpen)
        {
            Focus(FocusState.Programmatic);
        }
    }

    /// <summary>Behind the viewer there is a page that nobody sees. The keys must not end up there.</summary>
    private void OnFocusMoved(object? sender, object e) => DispatcherQueue.TryEnqueue(() =>
    {
        if (IsOpen && !DialogForm.IsOpen && VisualTreeHelper.GetOpenPopupsForXamlRoot(XamlRoot).Count == 0 &&
            IsHiddenOrNowhere(FocusManager.GetFocusedElement(XamlRoot) as DependencyObject))
        {
            Focus(FocusState.Programmatic);
        }
    });

    /// <summary>
    /// Messages, Undo and the transfers are above the viewer. They keep it, as a button that loses it while
    /// it is pressed does nothing.
    /// </summary>
    private bool IsHiddenOrNowhere(DependencyObject? focused) =>
        focused is null or ScrollViewer { Parent: null } ||
        VisualTreeHelper.GetParent(this) is Panel window &&
        window.Children.TakeWhile(child => child != this).Any(behind => IsInside(focused, behind));

    private async Task CopyAsync(NodeSummary photo)
    {
        if (PhotoTimeline.IsVideo(photo) || _vault is null || photo.SizeBytes > LargestPhoto)
        {
            return;
        }
        try
        {
            var file = (await _vault.PreviewFileAsync(photo.NodeId)).Data;
            var copy = await PhotoPreviews.StreamOfAsync(file);
            System.Security.Cryptography.CryptographicOperations.ZeroMemory(file);
            var data = new Windows.ApplicationModel.DataTransfer.DataPackage();
            data.SetBitmap(Windows.Storage.Streams.RandomAccessStreamReference.CreateFromStream(copy));
            Windows.ApplicationModel.DataTransfer.Clipboard.SetContent(data);
            _host?.Tell("Picture copied");
        }
        catch (Exception ex)
        {
            _host?.Failed("Could not copy the picture", ex);
        }
    }

    private void OnWheel(object sender, PointerRoutedEventArgs e)
    {
        var point = e.GetCurrentPoint(Zoomer);
        ZoomTo(ZoomNow * (point.Properties.MouseWheelDelta > 0 ? 1.25f : 0.8f), point.Position, animate: false);
        e.Handled = true;
    }

    private void OnKeyDown(object sender, KeyRoutedEventArgs e)
    {
        var middle = new Windows.Foundation.Point(Zoomer.ActualWidth / 2, Zoomer.ActualHeight / 2);
        var control = InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Control).HasFlag(CoreVirtualKeyStates.Down);
        // The arrows also move the slider of a video, once somebody has gone there with the Tab key.
        var inPlayer = _player is not null && e.OriginalSource is DependencyObject source && IsInside(source, _player);
        e.Handled = true;
        switch (e.Key)
        {
            case VirtualKey.Escape when _sliding:
                StopSlides();
                break;
            case VirtualKey.Escape when Zoomer.ZoomFactor > 1.01f:
                ZoomTo(1, middle);
                break;
            case VirtualKey.Escape:
                Close();
                break;
            case VirtualKey.Left when !inPlayer:
                Go(-1);
                break;
            case VirtualKey.Right when !inPlayer:
                Go(1);
                break;
            case VirtualKey.Home when !inPlayer:
                Go(-_tiles.Count);
                break;
            case VirtualKey.End when !inPlayer:
                Go(_tiles.Count);
                break;
            case VirtualKey.Space when !inPlayer && _player is not null && PlayerHost.Visibility == Visibility.Visible:
                if (_player.MediaPlayer.PlaybackSession.PlaybackState == MediaPlaybackState.Playing)
                {
                    _player.MediaPlayer.Pause();
                }
                else
                {
                    _player.MediaPlayer.Play();
                }
                break;
            case VirtualKey.Delete:
                // Held down, it must not go on with the next ones.
                if (!e.KeyStatus.WasKeyDown)
                {
                    OnDeleteClick(this, e);
                }
                break;
            case VirtualKey.C when control && Current is NodeSummary shown &&
                e.OriginalSource is not TextBlock { SelectedText.Length: > 0 }:
                _ = CopyAsync(shown);
                break;
            case VirtualKey.S when !control:
                if (!e.KeyStatus.WasKeyDown)
                {
                    OnStarClick(this, e);
                }
                break;
            case VirtualKey.I when !control:
                DetailsButton.IsChecked = DetailsButton.IsChecked != true;
                OnDetailsClick(this, e);
                break;
            case VirtualKey.F5 when _tiles.Count > 1:
                OnSlidesClick(this, e);
                break;
            case VirtualKey.Add or (VirtualKey)187:
                ZoomTo(ZoomNow * 1.5f, middle);
                break;
            case VirtualKey.Subtract or (VirtualKey)189:
                ZoomTo(ZoomNow / 1.5f, middle);
                break;
            default:
                e.Handled = false;
                break;
        }
    }

    private static bool IsInside(DependencyObject? child, DependencyObject parent)
    {
        for (; child is not null; child = VisualTreeHelper.GetParent(child))
        {
            if (ReferenceEquals(child, parent))
            {
                return true;
            }
        }
        return false;
    }

    private void OnFilmstripChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_choosing && Filmstrip.SelectedIndex >= 0 && Filmstrip.SelectedIndex != _at)
        {
            _at = Filmstrip.SelectedIndex;
            _ = ShowAsync();
        }
    }

    private void OnFilmstripContent(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.Item is PhotoTile tile && _previews is not null)
        {
            if (args.InRecycleQueue)
            {
                tile.Rest();
            }
            else
            {
                tile.Show(_previews, tile.Photo);
            }
        }
    }

    private void OnCloseClick(object sender, RoutedEventArgs e) => Close();

    private void OnPreviousClick(object sender, RoutedEventArgs e) => Go(-1);

    private void OnNextClick(object sender, RoutedEventArgs e) => Go(1);

    private void OnSlidesClick(object sender, RoutedEventArgs e)
    {
        if (_sliding)
        {
            StopSlides();
        }
        else
        {
            StartSlides();
        }
    }

    private void OnDetailsClick(object sender, RoutedEventArgs e)
    {
        DetailsPanel.Visibility = DetailsButton.IsChecked == true ? Visibility.Visible : Visibility.Collapsed;
        if (Current is NodeSummary photo)
        {
            _ = ShowDetailsAsync(photo);
        }
    }

    private void OnStarClick(object sender, RoutedEventArgs e)
    {
        if (Current is NodeSummary photo)
        {
            _ = _library?.StarAsync([photo], !photo.Starred);
        }
    }

    private void OnAlbumClick(object sender, RoutedEventArgs e)
    {
        if (Current is NodeSummary photo)
        {
            _ = _library?.AddToAlbumAsync([photo]);
        }
    }

    private void OnShareClick(object sender, RoutedEventArgs e)
    {
        if (Current is NodeSummary photo)
        {
            _ = _host?.ShareLinkAsync(photo);
        }
    }

    private void OnSaveClick(object sender, RoutedEventArgs e)
    {
        if (Current is NodeSummary photo)
        {
            _ = _host?.SaveCopiesAsync([photo]);
        }
    }

    private void OnDeleteClick(object sender, RoutedEventArgs e)
    {
        if (Current is not NodeSummary photo)
        {
            return;
        }
        _deleted.Add((_tiles[_at], _at));
        _tiles.RemoveAt(_at);
        _ = _library?.TrashAsync([photo]);
        if (_tiles.Count == 0)
        {
            Close();
            return;
        }
        _at = Math.Min(_at, _tiles.Count - 1);
        ShowStrip();
        Focus(FocusState.Programmatic);
        _ = ShowAsync();
    }
}
