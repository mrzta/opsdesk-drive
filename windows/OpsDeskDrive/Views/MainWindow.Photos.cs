using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Windows.Storage.Pickers;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;

namespace OpsDeskDrive;

/// <summary>What the Photos page and the viewer ask of the window.</summary>
public sealed partial class MainWindow : IPhotoHost
{
    /// <summary>Photos deleted within this time of each other are undone together.</summary>
    private static readonly TimeSpan SameSeries = TimeSpan.FromSeconds(8);
    private readonly List<DriveItemViewModel> _trashedInARow = [];
    /// <summary>Deleted as photos, while the list of files still has them.</summary>
    private readonly HashSet<string> _trashedAsPhotos = new(StringComparer.Ordinal);
    private DateTimeOffset _lastTrashed;
    private PhotoPreviews? _photoPreviews;

    private void InitializePhotos()
    {
        _photoPreviews = new PhotoPreviews(_vault, GetFolderLocation);
        PhotosPageControl.Initialize(_vault, _photoPreviews, this, _settings, _photoSearch.SearchAsync);
        PhotoViewerControl.Initialize(_vault, _photoPreviews, PhotosPageControl, this);
        PhotoViewerControl.Closed += last =>
        {
            if (last is not null && PhotosPageControl.Visibility == Visibility.Visible)
            {
                PhotosPageControl.GoTo(last);
            }
            else if (FilesPage.Visibility == Visibility.Visible)
            {
                TakeTrashedFromFiles();
            }
        };
    }

    private void ClearPhotos()
    {
        PhotoViewerControl.Close();
        PhotosPageControl.Clear();
        _photoPreviews?.Forget();
    }

    private static DriveItemViewModel ToItem(NodeSummary photo) => new(
        photo.NodeId, photo.ParentId, photo.IsDir, photo.Name, photo.Path, photo.SizeBytes, photo.MimeType, photo.Version, photo.UpdatedAt);

    /// <summary>A file of the Files page. A picture or video opens with the others that are on screen there.</summary>
    private async Task ShowPhotoAsync(DriveItemViewModel item)
    {
        // An SVG is shown as text, as it could hold scripts.
        var isPhoto = item.MimeType != "image/svg+xml" &&
            (item.MimeType.StartsWith("image/", StringComparison.Ordinal) || item.MimeType.StartsWith("video/", StringComparison.Ordinal));
        if (!isPhoto)
        {
            await PreviewDialog.OpenAsync(_vault, _shown, item.NodeId, Content.XamlRoot);
            return;
        }
        if (PhotosPageControl.Find(item.NodeId) is null)
        {
            await PhotosPageControl.LoadAsync();
        }
        var photos = _shown.Select(shown => PhotosPageControl.Find(shown.NodeId)).OfType<NodeSummary>().ToList();
        if (photos.Find(photo => photo.NodeId == item.NodeId) is NodeSummary first)
        {
            ((IPhotoHost)this).ShowPhotos(photos, first);
        }
        else
        {
            await PreviewDialog.OpenAsync(_vault, _shown, item.NodeId, Content.XamlRoot);
        }
    }

    void IPhotoHost.ShowPhotos(IReadOnlyList<NodeSummary> photos, NodeSummary first) => PhotoViewerControl.Open(photos, first);

    Task IPhotoHost.SaveCopiesAsync(IReadOnlyList<NodeSummary> photos) => SaveCopiesAsync(photos.Select(ToItem).ToList());

    async Task IPhotoHost.ShareLinkAsync(NodeSummary photo) => await DialogForm.ShowAsync(
        new ShareLinkDialog(photo.Name, photo.NodeId, photo.IsDir, _vault) { XamlRoot = Content.XamlRoot });

    /// <summary>
    /// Does not wait for anything else that is going on: somebody who sorts photos deletes one after the
    /// other. Undo brings back all of a quick series.
    /// </summary>
    async Task<IReadOnlyCollection<string>> IPhotoHost.TrashAsync(IReadOnlyList<NodeSummary> photos)
    {
        var items = photos.Select(ToItem).ToDictionary(item => item.NodeId, StringComparer.Ordinal);
        var (moved, problem) = await _vault.TrashFilesAsync(items.Keys);
        if (moved.Count > 0)
        {
            AppEventLog.Current.LogItemDeleted(DeleteKind.Trash, moved.Count);
            if (DateTimeOffset.UtcNow - _lastTrashed > SameSeries)
            {
                _trashedInARow.Clear();
            }
            _trashedInARow.AddRange(moved.Select(id => items[id]));
            _lastTrashed = DateTimeOffset.UtcNow;
            RecordTrash(_trashedInARow.ToList());
        }
        if (problem is not null)
        {
            ((IPhotoHost)this).Failed(
                photos.Count == 1 ? "Could not delete the photo" : $"{photos.Count - moved.Count} of {photos.Count} were not deleted", problem);
        }
        _trashedAsPhotos.UnionWith(moved);
        _lastLoad = default;
        if (FilesPage.Visibility == Visibility.Visible && !PhotoViewerControl.IsOpen)
        {
            // The viewer was closed before the server had answered.
            TakeTrashedFromFiles();
        }
        return moved.ToHashSet(StringComparer.Ordinal);
    }

    bool IPhotoHost.IsViewing => PhotoViewerControl.IsOpen;

    /// <summary>At once, and then with the list from the server.</summary>
    private void TakeTrashedFromFiles()
    {
        if (_trashedAsPhotos.Count == 0)
        {
            return;
        }
        SetAll(_all.Where(item => !_trashedAsPhotos.Contains(item.NodeId)).ToList());
        _trashedAsPhotos.Clear();
        ShowFolder(_folder);
        _ = ReloadQuietlyAsync(TimeSpan.Zero);
    }

    void IPhotoHost.ShowFullScreen(bool full)
    {
        AppWindow.SetPresenter(full
            ? Microsoft.UI.Windowing.AppWindowPresenterKind.FullScreen
            : Microsoft.UI.Windowing.AppWindowPresenterKind.Default);
        AppTitleBar.Visibility = VisibleIf(!full);
    }

    async void IPhotoHost.ShowInDrive(NodeSummary photo)
    {
        if (_index.Find(photo.NodeId) is null)
        {
            await RunBusyAsync("Loading files", LoadNodesInternalAsync);
        }
        await ShowActivatedItemAsync(photo.NodeId, versionHistory: false);
    }

    void IPhotoHost.Tell(string title, string message) => SetStatus(InfoBarSeverity.Success, title, message);

    void IPhotoHost.Failed(string title, Exception problem)
    {
        if (DriveVaultService.IsUnauthorized(problem))
        {
            OnSessionEnded();
            return;
        }
        AppEventLog.Current.LogActionFailed(AppAction.Other, problem);
        SetStatus(InfoBarSeverity.Error, title, DriveVaultService.FormatError(problem));
    }
}
