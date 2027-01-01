using System.Collections.ObjectModel;
using System.Diagnostics;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.Windows.Storage.Pickers;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;
using Windows.ApplicationModel.DataTransfer;
using Windows.Foundation;
using Windows.Storage;
using Windows.System;

namespace OpsDeskDrive;

/// <summary>The "My Drive" page, and the short messages at the bottom of the window.</summary>
public sealed partial class MainWindow
{
    private sealed record Place(string? FolderId, string Name)
    {
        public override string ToString() => Name;
    }

    private readonly ObservableCollection<DriveItemViewModel> _shown = new();
    private (string Search, IReadOnlyList<string> NodeIds) _photoHits = (string.Empty, []);
    private IReadOnlyList<DriveItemViewModel> _all = [];
    private FolderIndex<DriveItemViewModel> _index = FolderIndex<DriveItemViewModel>.Empty;
    private DispatcherTimer? _searchDelay;
    /// <summary>The open folder, or null at the top.</summary>
    private string? _folder;
    /// <summary>The folder and search whose items are in the list now.</summary>
    private (string? Folder, string Search) _shownPlace = (null, string.Empty);
    private string _sortBy = "Name";
    private bool _descending;
    private DateTimeOffset _lastLoad;
    private DispatcherTimer? _hideStatus;
    private bool _hasLoadedNodes;
    private int _loadingNodes;
    private bool _loadingFiles;
    private ActivationRequest? _pendingActivation;

    private List<DriveItemViewModel> Selected => FilesListView.SelectedItems.OfType<DriveItemViewModel>().ToList();

    // -------------------------------------------------------------------------
    // What is shown
    // -------------------------------------------------------------------------

    private Task LoadNodesInternalAsync() => LoadNodesInternalAsync(mayAsk: true);

    private async Task LoadNodesInternalAsync(bool mayAsk)
    {
        try
        {
            await LoadNodesOnceAsync();
        }
        catch (DriveException.OlderCopy) when (mayAsk)
        {
            if (!await GoOnWithOlderCopyAsync())
            {
                throw;
            }
            await LoadNodesOnceAsync();
        }
    }

    /// <returns>Whether the person chose to.</returns>
    private async Task<bool> GoOnWithOlderCopyAsync()
    {
        if (!await OlderCopyDialog.AskAsync(Content.XamlRoot))
        {
            return false;
        }
        await _vault.AcceptOlderCopyAsync();
        if (SyncStatusService.IsRunning())
        {
            // It keeps its own record, and waits for the same answer.
            await SyncStatusService.SendAsync("accept-older-copy");
        }
        return true;
    }

    private async Task LoadNodesOnceAsync()
    {
        var sessionToken = _vault.SessionToken;
        _loadingNodes++;
        try
        {
            var items = await _vault.ListNodesAsync();
            // Signing out or switching accounts while the list was on its way must not bring it back.
            if (_vault.SessionToken != sessionToken)
            {
                return;
            }
            var index = await Task.Run(() => FolderIndex<DriveItemViewModel>.Build(
                items, static i => i.NodeId, static i => i.ParentId));
            if (_vault.SessionToken != sessionToken)
            {
                return;
            }
            SetAll(items, index);
            _trashedAsPhotos.Clear();
            _hasLoadedNodes = true;
            _lastLoad = DateTimeOffset.UtcNow;
            ShowFolder(_folder);
            if (PhotosPageControl.Visibility == Visibility.Visible || PhotoViewerControl.IsOpen)
            {
                // After an upload or an undo, for example.
                _ = PhotosPageControl.LoadAsync();
            }
        }
        finally
        {
            _loadingNodes--;
        }
    }

    /// <summary>Pick up changes made elsewhere, without a message if that fails.</summary>
    private async Task ReloadQuietlyAsync(TimeSpan atMostEvery)
    {
        if (_isBusy || _loadingNodes > 0 || !_vault.IsConnected || DateTimeOffset.UtcNow - _lastLoad < atMostEvery)
        {
            return;
        }
        _ = StorageUsageFooter.LoadAsync();
        var sessionToken = _vault.SessionToken;
        try
        {
            await LoadNodesInternalAsync(mayAsk: false);
            if (_vault.SessionToken != sessionToken)
            {
                ClearFiles();
            }
        }
        catch
        {
            // The Refresh button tells what is wrong.
        }
    }

    private void ClearFiles()
    {
        SetAll([]);
        _trashedAsPhotos.Clear();
        _hasLoadedNodes = false;
        ShowFolder(null);
    }

    private void SetAll(
        IReadOnlyList<DriveItemViewModel> items,
        FolderIndex<DriveItemViewModel>? index = null)
    {
        _all = items;
        _index = index ?? FolderIndex<DriveItemViewModel>.Build(
            items, static i => i.NodeId, static i => i.ParentId);
    }

    /// <summary>A ring where the list goes, and no empty message before the first load is in.</summary>
    private void SetFilesLoading(bool loading)
    {
        _loadingFiles = loading;
        FilesLoadingRing.IsActive = loading;
        FilesLoadingRing.Visibility = VisibleIf(loading);
        EmptyState.Visibility = VisibleIf(!loading && _shown.Count == 0);
    }

    private void ShowFolder(string? folder)
    {
        _searchDelay?.Stop();

        var places = new List<Place>();
        for (var id = folder; id is not null && places.Count < 100 && _index.Find(id) is { } item; id = item.ParentId)
        {
            places.Insert(0, new Place(id, item.Name));
        }
        // The folder may have been removed meanwhile.
        _folder = places.Count > 0 ? folder : null;
        places.Insert(0, new Place(null, "My Drive"));
        PlaceBar.ItemsSource = places;

        var search = SearchBox.Text.Trim();
        var items = search.Length > 0
            ? _index.All.Where(i => i.Name.Contains(search, StringComparison.OrdinalIgnoreCase))
                .Select(i => i with { Shown = i.Path })
            // An item whose folder is missing is shown at the top, so that it can still be reached.
            : _index.ChildrenOf(_folder);
        var samePlace = _shownPlace == (_folder, search);
        _shownPlace = (_folder, search);
        var shown = Sort(items).ToList();
        if (search.Length > 0 && _photoHits.Search == search)
        {
            // The best first, after what has the words in its name.
            var named = shown.Select(i => i.NodeId).ToHashSet(StringComparer.Ordinal);
            shown.AddRange(_photoHits.NodeIds
                .Where(id => !named.Contains(id))
                .Select(_index.Find)
                .OfType<DriveItemViewModel>()
                .Select(i => i with { Shown = i.Path }));
        }
        ShowItems(shown, samePlace);
        FilesGrid.SetFolder(_folder, search);

        EmptyState.Visibility = VisibleIf(!_loadingFiles && _shown.Count == 0);
        EmptyStateTitle.Text = search.Length > 0 ? "Nothing found" : "Drop files here";
        EmptyStateText.Text = search.Length > 0
            ? _photoSearch.IsOn
                ? "No file or folder has that in its name, and no photo seems to show it."
                : "No file or folder has that in its name."
            : "Or choose New to upload. They also appear in File Explorer.";
        NameColumn.Content = ColumnTitle("Name", "Name");
        ModifiedColumn.Content = ColumnTitle("Modified", "Modified");
        SizeColumn.Content = ColumnTitle("Size", "Size");
        AppTitleBar.IsBackButtonVisible = _folder is not null && FilesPage.Visibility == Visibility.Visible;
        UpdateActionButtons();
    }

    /// <summary>In the same place, changes only what differs, so selection and scroll position stay.</summary>
    private void ShowItems(List<DriveItemViewModel> items, bool samePlace)
    {
        if (items.SequenceEqual(_shown))
        {
            // Exactly the same items: nothing is touched.
            return;
        }
        var changes = samePlace ? ItemListDiff.Compute(_shown, items, static i => i.NodeId) : null;
        if (changes is null)
        {
            var selected = Selected.Select(i => i.NodeId).ToHashSet(StringComparer.Ordinal);
            // Set aside, so that the list is laid out once instead of after every item.
            FilesListView.ItemsSource = null;
            _shown.Clear();
            foreach (var item in items)
            {
                _shown.Add(item);
            }
            FilesListView.ItemsSource = _shown;
            if (selected.Count > 0)
            {
                foreach (var item in items.Where(i => selected.Contains(i.NodeId)))
                {
                    FilesListView.SelectedItems.Add(item);
                }
            }
            return;
        }
        if (changes.Count == 0)
        {
            return;
        }

        var keepSelected = Selected.Select(i => i.NodeId).ToHashSet(StringComparer.Ordinal);
        foreach (var change in changes)
        {
            switch (change.Kind)
            {
                case ItemListChangeKind.Remove:
                    _shown.RemoveAt(change.Index);
                    break;
                case ItemListChangeKind.Insert:
                    _shown.Insert(change.Index, change.Item!);
                    break;
                case ItemListChangeKind.Move:
                    _shown.Move(change.FromIndex, change.Index);
                    break;
                case ItemListChangeKind.Replace:
                    _shown[change.Index] = change.Item!;
                    break;
            }
        }

        // A replaced item is a new object for the same id: put the selection back.
        if (keepSelected.Count > 0)
        {
            FilesListView.SelectedItems.Clear();
            foreach (var item in _shown)
            {
                if (keepSelected.Contains(item.NodeId))
                {
                    FilesListView.SelectedItems.Add(item);
                }
            }
        }
    }

    private string ColumnTitle(string column, string title) =>
        column != _sortBy ? title : title + (_descending ? "  \u2193" : "  \u2191");

    private IEnumerable<DriveItemViewModel> Sort(IEnumerable<DriveItemViewModel> items)
    {
        var folders = items.OrderByDescending(i => i.IsDir);
        var names = StringComparer.CurrentCultureIgnoreCase;
        return (_sortBy, _descending) switch
        {
            ("Modified", false) => folders.ThenBy(i => i.UpdatedAtUnix).ThenBy(i => i.Name, names),
            ("Modified", true) => folders.ThenByDescending(i => i.UpdatedAtUnix).ThenBy(i => i.Name, names),
            ("Size", false) => folders.ThenBy(i => i.SizeBytes).ThenBy(i => i.Name, names),
            ("Size", true) => folders.ThenByDescending(i => i.SizeBytes).ThenBy(i => i.Name, names),
            (_, true) => folders.ThenByDescending(i => i.Name, names),
            _ => folders.ThenBy(i => i.Name, names),
        };
    }

    private void OnColumnClick(object sender, RoutedEventArgs e)
    {
        var column = (string)((Button)sender).Tag;
        // The newest and the biggest are what people look for first.
        _descending = column == _sortBy ? !_descending : column != "Name";
        _sortBy = column;
        ShowFolder(_folder);
    }

    private void OnSearchChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs e)
    {
        if (PhotosPageControl.Visibility == Visibility.Visible)
        {
            PhotosPageControl.Search(sender.Text.Trim());
            return;
        }
        if (sender.Text.Length > 0)
        {
            MainNavigation.SelectedItem = FilesNavItem;
            // Wait for a pause in the typing.
            if (_searchDelay is null)
            {
                _searchDelay = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(180) };
                _searchDelay.Tick += (_, _) =>
                {
                    ShowFolder(_folder);
                    _ = FindPhotosAsync(SearchBox.Text.Trim());
                };
            }
            _searchDelay.Stop();
            _searchDelay.Start();
            return;
        }
        _searchDelay?.Stop();
        // Going to a folder clears the search and has shown it already.
        if (_shownPlace.Search.Length > 0)
        {
            ShowFolder(_folder);
        }
    }

    private async Task FindPhotosAsync(string search)
    {
        if (search.Length < 2 || !_photoSearch.IsOn)
        {
            return;
        }
        try
        {
            var found = await _photoSearch.SearchAsync(search);
            // The person may have typed on, or signed out.
            if (found.Count > 0 && SearchBox.Text.Trim() == search)
            {
                _photoHits = (search, found);
                ShowFolder(_folder);
            }
        }
        catch (Exception ex)
        {
            // The files that were found by name are there all the same.
            AppEventLog.Current.LogActionFailed(AppAction.Other, ex);
        }
    }

    private void OnPlaceClicked(BreadcrumbBar sender, BreadcrumbBarItemClickedEventArgs e) =>
        GoTo((e.Item as Place)?.FolderId);

    private void OnBackRequested(TitleBar sender, object e) =>
        GoTo(_index.Find(_folder)?.ParentId);

    private void GoTo(string? folder)
    {
        FilesListView.SelectedItems.Clear();
        _folder = folder;
        SearchBox.Text = string.Empty;
        ShowFolder(folder);
    }

    // -------------------------------------------------------------------------
    // Opening at an item from File Explorer
    // -------------------------------------------------------------------------

    /// <summary>Show the item that File Explorer's right-click menu asked for.</summary>
    public void HandleActivation(ActivationRequest request)
    {
        if (request.Action == ActivationAction.Join)
        {
            ShowInvitation(request);
            return;
        }
        if (request.Action == ActivationAction.SharedFolder)
        {
            if (!_vault.IsConnected && RestoringView.Visibility != Visibility.Visible)
            {
                SetStatus(InfoBarSeverity.Informational, "Sign in first", "Then you see the shared folder that you are invited to.");
            }
        }
        else if (request.Action == ActivationAction.None || request.NodeId is null)
        {
            return;
        }
        _pendingActivation = request;
        ApplyPendingActivation();
    }

    /// <summary>From the link of an invitation straight to the choice of a password.</summary>
    private void ShowInvitation(ActivationRequest request)
    {
        if (_vault.IsConnected || RestoringView.Visibility == Visibility.Visible)
        {
            SetStatus(InfoBarSeverity.Warning, "You are signed in already", "Sign out in Settings first, then open the invitation again.");
            return;
        }
        ServerPanel.Visibility = Visibility.Visible;
        AuthServerUrlBox.Text = $"https://{request.Server}";
        AuthPasswordBox.Password = request.Code ?? string.Empty;
        AuthEmailBox.Text = string.Empty;
        _suggestedName = request.Name;
        _ = SignInAsync();
    }

    private string? _suggestedName;

    private void ApplyPendingActivation()
    {
        var request = _pendingActivation;
        if (request is null || !_vault.IsConnected || !_hasLoadedNodes)
        {
            return;
        }
        _pendingActivation = null;
        if (request is { Action: ActivationAction.SharedFolder, Server: { } server, Code: { } code })
        {
            MainNavigation.SelectedItem = SharedFoldersNavItem;
            _ = SharedFoldersPageControl.JoinAsync(server, code);
            return;
        }
        if (request.NodeId is null)
        {
            return;
        }
        _ = ShowActivatedItemAsync(request.NodeId, request.Action == ActivationAction.VersionHistory);
    }

    private async Task ShowActivatedItemAsync(string nodeId, bool versionHistory)
    {
        var item = _index.Find(nodeId);
        if (item is null)
        {
            SetStatus(InfoBarSeverity.Warning, "Item not found", "It may have been moved or deleted.");
            return;
        }
        if (versionHistory && item.IsDir)
        {
            SetStatus(InfoBarSeverity.Warning, "Version history", "Folders do not have version history.");
            return;
        }

        MainNavigation.SelectedItem = FilesNavItem;
        ShowPage("Files");
        if (!versionHistory && item.IsDir)
        {
            GoTo(item.NodeId);
            return;
        }

        GoTo(item.ParentId);
        var shown = _shown.FirstOrDefault(i => string.Equals(i.NodeId, nodeId, StringComparison.OrdinalIgnoreCase));
        if (shown is not null)
        {
            FilesListView.SelectedItems.Clear();
            FilesListView.SelectedItems.Add(shown);
            FilesListView.ScrollIntoView(shown);
        }
        if (!versionHistory)
        {
            return;
        }
        if (shown is null)
        {
            SetStatus(InfoBarSeverity.Warning, "Item not found", "It may have been moved or deleted.");
            return;
        }

        var dialog = new VersionsDialog(_vault, shown.NodeId, shown.Name) { XamlRoot = Content.XamlRoot };
        if (await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary)
        {
            await RunBusyAsync("Refreshing", LoadNodesInternalAsync);
        }
    }

    // -------------------------------------------------------------------------
    // Choosing and opening
    // -------------------------------------------------------------------------

    private void OnFileSelectionChanged(object sender, SelectionChangedEventArgs e) => UpdateActionButtons();

    private void OnFileDoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is DriveItemViewModel item)
        {
            Open(item);
        }
    }

    private void OnFilesKeyDown(object sender, KeyRoutedEventArgs e)
    {
        var selected = Selected;
        switch (e.Key)
        {
            case VirtualKey.Enter when selected.Count == 1:
                Open(selected[0]);
                break;
            case VirtualKey.Space when selected is [{ IsDir: false } file] && !_isBusy:
                _ = ShowPhotoAsync(file);
                break;
            case VirtualKey.Delete when selected.Count > 0:
                OnDeleteClick(sender, e);
                break;
            case VirtualKey.F2 when selected.Count == 1:
                OnRenameClick(sender, e);
                break;
            case VirtualKey.F5:
                OnRefreshClick(sender, e);
                break;
            case VirtualKey.Back when _folder is not null:
                OnBackRequested(AppTitleBar, e);
                break;
            default:
                return;
        }
        e.Handled = true;
    }

    private void OnFileContextRequested(UIElement sender, ContextRequestedEventArgs e)
    {
        var item = (e.OriginalSource as FrameworkElement)?.DataContext switch
        {
            DriveItemViewModel direct => direct,
            GridTile tile => tile.Item,
            _ => (e.OriginalSource as GridViewItem)?.Content is GridTile gridTile
                ? gridTile.Item
                : (e.OriginalSource as ListViewItem)?.Content as DriveItemViewModel,
        };
        var anchor = sender as ListViewBase ?? FilesListView;
        var menu = new MenuFlyout();
        void Add(string text, string glyph, RoutedEventHandler click)
        {
            var entry = new MenuFlyoutItem { Text = text, Icon = new FontIcon { Glyph = glyph } };
            entry.Click += click;
            menu.Items.Add(entry);
        }

        if (item is null)
        {
            Add("Upload files", "\uE898", OnUploadClick);
            Add("New folder", "\uE8F4", OnNewFolderClick);
        }
        else
        {
            if (!FilesListView.SelectedItems.Contains(item))
            {
                FilesListView.SelectedItems.Clear();
                FilesListView.SelectedItems.Add(item);
            }
            var one = FilesListView.SelectedItems.Count == 1;
            var files = Selected.All(i => !i.IsDir);
            if (one) Add("Open", "\uE8E5", (_, _) => Open(item));
            if (one && files) Add("Preview", "\uE890", (_, _) => _ = ShowPhotoAsync(item));
            if (one) Add("Share link", "\uE71B", OnShareLinkClick);
            if (one && !files) Add("Share with people", "\uE902", OnSharePeopleClick);
            if (Selected.Count > 0) Add("Download", "\uE896", OnDownloadClick);
            if (one) Add("Rename", "\uE8AC", OnRenameClick);
            Add("Move to", "\uE8DE", OnMoveClick);
            if (files) Add("Make a copy", "\uE8C8", OnMakeCopyClick);
            var starred = Selected.All(i => i.Starred);
            Add(starred ? "Remove from Starred" : "Add to Starred", starred ? "\uE735" : "\uE734", (_, _) => _ = StarAsync(!starred));
            if (one && files) Add("Version history", "\uE81C", OnVersionHistoryClick);
            menu.Items.Add(new MenuFlyoutSeparator());
            Add("Move to trash", "\uE74D", OnDeleteClick);
        }
        if (e.TryGetPosition(anchor, out Point at))
        {
            menu.ShowAt(anchor, at);
        }
        else
        {
            menu.ShowAt((FrameworkElement)e.OriginalSource);
        }
        e.Handled = true;
    }

    private async void Open(DriveItemViewModel item)
    {
        if (item.IsDir)
        {
            GoTo(item.NodeId);
            return;
        }

        // Through the folder in File Explorer, so that changes made to the file are saved back.
        var folder = GetFolderLocation();
        var opened = await Task.Run(() =>
        {
            try
            {
                if (LocalPath.For(folder, item.Path) is not { } path || !File.Exists(path))
                {
                    return false;
                }
                Process.Start(new ProcessStartInfo(path) { UseShellExecute = true });
                return true;
            }
            catch
            {
                return false;
            }
        });
        if (!opened)
        {
            SetStatus(InfoBarSeverity.Warning, $"Couldn't open {item.Name}", "It may still be syncing. You can download it instead.");
        }
    }

    // -------------------------------------------------------------------------
    // Adding
    // -------------------------------------------------------------------------

    // Microsoft.Windows.Storage.Pickers, because the older Windows.Storage.Pickers crash the app when
    // it runs as administrator.
    private FileOpenPicker CreateUploadPicker()
    {
        var picker = new FileOpenPicker(AppWindow.Id);
        picker.FileTypeFilter.Add("*");
        return picker;
    }

    private FileSavePicker CreateSavePicker(string fileName)
    {
        var picker = new FileSavePicker(AppWindow.Id) { SuggestedFileName = fileName };
        var ext = Path.GetExtension(fileName);
        if (!string.IsNullOrEmpty(ext))
        {
            picker.FileTypeChoices.Add(
                $"{ext.TrimStart('.').ToUpperInvariant()} File",
                new List<string> { ext });
        }
        else
        {
            picker.FileTypeChoices.Add("Binary File", new List<string> { ".bin" });
        }
        return picker;
    }

    /// <summary>Returns the chosen path, or null if the user cancelled or the picker failed.</summary>
    private async Task<string?> PickPathAsync(Func<Task<string?>> pick)
    {
        try
        {
            return await pick();
        }
        catch (Exception ex)
        {
            AppEventLog.Current.LogActionFailed(AppAction.FilePicker, ex);
            SetStatus(InfoBarSeverity.Error, "Could not open the file picker", ErrorText.FormatError(ex));
            return null;
        }
    }

    private async void OnUploadClick(object sender, RoutedEventArgs e)
    {
        try
        {
            var files = await CreateUploadPicker().PickMultipleFilesAsync();
            await UploadAsync(files.Select(f => f.Path).ToList());
        }
        catch (Exception ex)
        {
            AppEventLog.Current.LogActionFailed(AppAction.FilePicker, ex);
            SetStatus(InfoBarSeverity.Error, "Could not open the file picker", ErrorText.FormatError(ex));
        }
    }

    private async void OnUploadFolderClick(object sender, RoutedEventArgs e)
    {
        var path = await PickPathAsync(async () => (await new FolderPicker(AppWindow.Id).PickSingleFolderAsync())?.Path);
        if (path is not null)
        {
            await UploadAsync(new[] { path });
        }
    }

    private void OnFilesDragOver(object sender, DragEventArgs e)
    {
        if (e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = "Upload";
        }
    }

    private async void OnFilesDrop(object sender, DragEventArgs e)
    {
        if (!e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            return;
        }
        try
        {
            var items = await e.DataView.GetStorageItemsAsync();
            await UploadAsync(items.Select(i => i.Path).Where(p => p.Length > 0).ToList());
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Could not read what was dropped", ErrorText.FormatError(ex));
        }
    }

    /// <summary>
    /// Upload files, and folders with everything in them, to the open folder. From the Photos page, which
    /// shows no folder, they go into one called Photos.
    /// </summary>
    private async Task UploadAsync(IReadOnlyList<string> paths)
    {
        if (paths.Count == 0 || !_vault.IsConnected)
        {
            return;
        }
        if (SharedFoldersPageControl.IsInFolder)
        {
            SharedFoldersPageControl.Upload(paths);
            return;
        }
        var into = _folder;
        if (PhotosPageControl.Visibility == Visibility.Visible)
        {
            try
            {
                into = await _vault.CreateFolderAsync("Photos", null);
            }
            catch (Exception ex)
            {
                ((IPhotoHost)this).Failed("Could not add the photos", ex);
                return;
            }
        }
        TransfersPanelControl.EnqueueUploadPaths(paths, into, _index.ChildrenOf(into).Select(item => item.Name));
    }

    private async void OnTransferFinished(TransferItem item)
    {
        if (item.Direction != TransferDirection.Upload ||
            item.State != TransferState.Completed ||
            !_vault.IsConnected)
        {
            return;
        }
        _ = SharedFoldersPageControl.OnUploadedAsync();
        // With thousands of files, loading the list after each one would take longer than sending them.
        if (TransfersPanelControl.IsBusy && DateTimeOffset.UtcNow - _lastLoad < TimeSpan.FromSeconds(5))
        {
            return;
        }
        try
        {
            await LoadNodesInternalAsync();
            _ = StorageUsageFooter.LoadAsync();
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            OnSessionEnded();
        }
        catch
        {
            // The next refresh will show the uploaded file.
        }
    }

    private async void OnNewFolderClick(object sender, RoutedEventArgs e)
    {
        if (SharedFoldersPageControl.IsInFolder)
        {
            await SharedFoldersPageControl.AddFolderAsync();
            return;
        }
        var name = await AskNameAsync("New folder", "Create", "Untitled folder");
        if (name is not null)
        {
            var parent = _folder;
            await RunBusyAsync("Creating folder", async () =>
            {
                await _vault.CreateFolderAsync(name, parent);
                await LoadNodesInternalAsync();
            });
        }
    }

    private async void OnRenameClick(object sender, RoutedEventArgs e)
    {
        if (Selected is not [var item])
        {
            return;
        }
        var name = await AskNameAsync("Rename", "Rename", item.Name);
        if (name is not null && name != item.Name)
        {
            await RunBusyAsync("Renaming", async () =>
            {
                await _vault.RenameAsync(item, name);
                await LoadNodesInternalAsync();
                RecordRename(item, name);
            });
        }
    }

    private async void OnMoveClick(object sender, RoutedEventArgs e)
    {
        var items = Selected;
        if (items.Count == 0)
        {
            return;
        }

        var dialog = new MoveDialog(_all, items, _folder) { XamlRoot = Content.XamlRoot };
        if (await DialogForm.AskAsync(
            dialog,
            Content.XamlRoot,
            dialog.ProblemBar,
            dialog.BusyBar,
            dialog.CheckDestination,
            async () =>
            {
                await RunBusyAsync("Moving", async () =>
                {
                    foreach (var item in items)
                    {
                        await _vault.MoveAsync(item, dialog.SelectedFolderId);
                    }
                    await LoadNodesInternalAsync();
                    RecordMove(items, dialog.SelectedFolderId);
                });
            }))
        {
            FilesListView.SelectedItems.Clear();
        }
    }

    private async Task<string?> AskNameAsync(string title, string action, string name)
    {
        var box = new TextBox { Text = name, MinWidth = 340 };
        AutomationProperties.SetName(box, title == "Rename" ? "New file or folder name" : "File or folder name");
        var dialog = new ContentDialog
        {
            Title = title,
            Content = box,
            PrimaryButtonText = action,
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot,
        };
        // Leave the ending of a file name alone, as File Explorer does.
        box.Loaded += (_, _) =>
        {
            box.Focus(FocusState.Programmatic);
            var stem = Path.GetFileNameWithoutExtension(name).Length;
            box.Select(0, stem > 0 ? stem : name.Length);
        };
        box.TextChanged += (_, _) => dialog.IsPrimaryButtonEnabled = box.Text.Trim().Length > 0;
        return await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary ? box.Text.Trim() : null;
    }

    // -------------------------------------------------------------------------
    // With the chosen files
    // -------------------------------------------------------------------------

    private async void OnDownloadClick(object sender, RoutedEventArgs e) => await SaveCopiesAsync(Selected);

    private async Task SaveCopiesAsync(IReadOnlyList<DriveItemViewModel> files)
    {
        if (files.Count == 0)
        {
            return;
        }
        if (files.Any(i => i.IsDir))
        {
            await DownloadDialog.StartAsync(
                AppWindow.Id, Content.XamlRoot, _vault, _all, files, OnSessionEnded);
            return;
        }

        var target = files.Count == 1
            ? await PickPathAsync(async () => (await CreateSavePicker(files[0].Name).PickSaveFileAsync())?.Path)
            : await PickPathAsync(async () => (await new FolderPicker(AppWindow.Id).PickSingleFolderAsync())?.Path);
        if (target is null)
        {
            return;
        }

        var reserved = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var file in files)
        {
            var destination = files.Count == 1 ? target : FreePath(target, file.Name, reserved);
            reserved.Add(destination);
            TransfersPanelControl.EnqueueDownload(file.NodeId, file.Name, destination);
        }
    }

    /// <summary>A path in the folder that is not taken, for a name that Windows may not allow.</summary>
    private static string FreePath(string folder, string name, ISet<string>? reserved = null)
    {
        name = string.Join("_", name.Split(Path.GetInvalidFileNameChars())).TrimEnd('.', ' ');
        name = name.Length == 0 ? "file" : name;
        var path = Path.Combine(folder, name);
        for (var n = 2; Path.Exists(path) || reserved?.Contains(path) == true; n++)
        {
            path = Path.Combine(folder, $"{Path.GetFileNameWithoutExtension(name)} ({n}){Path.GetExtension(name)}");
        }
        return path;
    }

    private async void OnDeleteClick(object sender, RoutedEventArgs e) => await MoveToTrashAsync(Selected);

    private async Task MoveToTrashAsync(IReadOnlyList<DriveItemViewModel> items)
    {
        if (items.Count == 0)
        {
            return;
        }

        // No question first: everything can be brought back from the trash.
        await RunBusyAsync("Moving to trash", async () =>
        {
            var moved = new List<DriveItemViewModel>();
            try
            {
                foreach (var item in items)
                {
                    await _vault.DeleteNodeAsync(item.NodeId);
                    moved.Add(item);
                }
            }
            finally
            {
                if (moved.Count > 0)
                {
                    AppEventLog.Current.LogItemDeleted(DeleteKind.Trash, moved.Count);
                }
                // What did move can be undone, also when the rest failed.
                RecordTrash(moved);
                try
                {
                    await LoadNodesInternalAsync();
                }
                catch when (moved.Count < items.Count)
                {
                    // Why an item could not be moved matters more.
                }
            }
        });
    }

    private async void OnVersionHistoryClick(object sender, RoutedEventArgs e)
    {
        if (Selected is not [{ IsDir: false } file])
        {
            return;
        }

        var dialog = new VersionsDialog(_vault, file.NodeId, file.Name) { XamlRoot = Content.XamlRoot };
        if (await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary)
        {
            await RunBusyAsync("Refreshing", LoadNodesInternalAsync);
        }
    }

    private async void OnShareLinkClick(object sender, RoutedEventArgs e)
    {
        if (Selected is [var item])
        {
            await DialogForm.ShowAsync(new ShareLinkDialog(item.Name, item.NodeId, item.IsDir, _vault) { XamlRoot = Content.XamlRoot });
            RefreshDetailsNow();
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        if (_vault.IsConnected)
        {
            await RunBusyAsync("Refreshing", LoadNodesInternalAsync);
        }
    }

    private void UpdateActionButtons()
    {
        var selected = Selected;
        var ready = !_isBusy;
        var oneFile = selected is [{ IsDir: false }];
        NewButton.IsEnabled = ready;
        RefreshButton.IsEnabled = ready;
        SelectionBar.Visibility = VisibleIf(selected.Count > 0);
        ShareButton.IsEnabled = ready && selected.Count == 1;
        StarButton.IsEnabled = ready && selected.Count > 0;
        DownloadButton.IsEnabled = ready && selected.Count > 0;
        RenameButton.IsEnabled = ready && selected.Count == 1;
        MoveButton.IsEnabled = ready;
        VersionsButton.IsEnabled = ready && oneFile;
        DeleteButton.IsEnabled = ready;
    }

    private static string Count(int n, string what) => n == 1 ? $"1 {what}" : $"{n} {what}s";

    // -------------------------------------------------------------------------
    // Messages
    // -------------------------------------------------------------------------

    private async Task RunBusyAsync(string what, Func<Task> action)
    {
        if (_isBusy)
        {
            SetStatus(InfoBarSeverity.Warning, "One moment", "Something else is still being finished.");
            return;
        }

        SetBusy(true, what);
        try
        {
            await action();
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            OnSessionEnded();
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.Other, OfflineOperation.VaultRequest, ex);
            SetStatus(InfoBarSeverity.Error, "That did not work", ErrorText.FormatError(ex));
        }
        finally
        {
            SetBusy(false, null);
        }
    }

    private void SetBusy(bool busy, string? what)
    {
        _isBusy = busy;
        BusyRing.IsActive = busy;
        BusyRing.Visibility = VisibleIf(busy);
        SignOutButton.IsEnabled = !busy;
        if (what is not null)
        {
            SetStatus(InfoBarSeverity.Informational, what, string.Empty);
        }
        else if (StatusBar.Severity == InfoBarSeverity.Informational)
        {
            // Only what is being done is said this way, and it is done now.
            SetStatus(null);
        }
        UpdateActionButtons();
        if (!busy)
        {
            ApplyPendingActivation();
        }
    }

    private void SetStatus(InfoBarSeverity? severity, string title = "", string message = "")
    {
        _hideStatus?.Stop();
        StatusBar.IsOpen = severity is not null;
        if (severity is null)
        {
            return;
        }
        StatusBar.Severity = severity.Value;
        StatusBar.Title = title;
        StatusBar.Message = message;
        if (severity == InfoBarSeverity.Success)
        {
            _hideStatus ??= CreateHideTimer();
            _hideStatus.Start();
        }
    }

    private DispatcherTimer CreateHideTimer()
    {
        var timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(5) };
        timer.Tick += (_, _) => SetStatus(null);
        return timer;
    }
}
