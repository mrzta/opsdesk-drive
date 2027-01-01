using System.Collections.ObjectModel;
using System.ComponentModel;
using System.Diagnostics;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.Windows.Storage.Pickers;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace OpsDeskDrive.Views;

internal sealed record SharedFolderRowViewModel(SharedFolder Folder)
{
    public string Name => SharedFolders.NameOf(Folder);

    public string Details => SharedFolders.Describe(Folder);
}

/// <summary>The folders that several people share, and what is in the one that is open.</summary>
public sealed partial class SharedFoldersPage : UserControl
{
    private const string Home = "Shared folders";

    private sealed record Place(int Depth, string? FolderId, string Name)
    {
        public override string ToString() => Name;
    }

    private readonly ObservableCollection<SharedFolderRowViewModel> _folders = new();
    /// <summary>Kept until signing out, since uploads go on while another page is open.</summary>
    private readonly Dictionary<string, DriveVaultService> _opened = new(StringComparer.Ordinal);
    private DriveVaultService? _vault;
    private TransfersPanel? _transfers;
    private Func<string>? _serverUrl;
    private Action? _sessionEnded;
    private WindowId _window;
    private SharedFolder? _open;
    private string? _place;
    private bool _inTrash;
    private bool _busy;
    /// <summary>Counts up when somebody signs out, so that nothing of theirs is shown afterwards.</summary>
    private int _session;
    private IReadOnlyList<DriveItemViewModel> _all = [];
    private FolderIndex<DriveItemViewModel> _index = FolderIndex<DriveItemViewModel>.Empty;
    private DateTimeOffset _lastLoad;

    public SharedFoldersPage()
    {
        InitializeComponent();
        FoldersListView.ItemsSource = _folders;
    }

    internal void Initialize(
        DriveVaultService vault, TransfersPanel transfers, WindowId window, Func<string> serverUrl, Action sessionEnded)
    {
        (_vault, _transfers, _window, _serverUrl, _sessionEnded) = (vault, transfers, window, serverUrl, sessionEnded);
    }

    /// <summary>Nothing from the last account may stay after signing out, and no key either.</summary>
    public void ResetSession()
    {
        _session++;
        foreach (var vault in _opened.Values)
        {
            vault.Dispose();
        }
        _opened.Clear();
        _folders.Clear();
        PageStatus.IsOpen = false;
        CloseFolder();
        SetBusy(false);
    }

    public Task LoadAsync() => _open is null ? RunAsync(LoadFoldersAsync) : RunAsync(LoadFilesAsync);

    // -------------------------------------------------------------------------
    // The list of shared folders
    // -------------------------------------------------------------------------

    private async Task LoadFoldersAsync()
    {
        var session = _session;
        var folders = await _vault!.ListSharedFoldersAsync();
        if (session != _session)
        {
            return;
        }
        ShowFolders(folders);
    }

    private void ShowFolders(IReadOnlyList<SharedFolder> folders)
    {
        _folders.Clear();
        foreach (var folder in folders.OrderBy(SharedFolders.NameOf, StringComparer.CurrentCultureIgnoreCase))
        {
            _folders.Add(new SharedFolderRowViewModel(folder));
        }
        NoFolders.Visibility = VisibleIf(_folders.Count == 0);
    }

    private async void OnFolderClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is SharedFolderRowViewModel { Folder: { Name: not null } folder })
        {
            await RunAsync(() => OpenAsync(folder));
        }
    }

    private async void OnNewClick(object sender, RoutedEventArgs e)
    {
        if (await AskNameAsync("New shared folder", "Create", string.Empty) is not { } name)
        {
            return;
        }
        await RunAsync(async () =>
        {
            var id = await _vault!.CreateSharedFolderAsync(name);
            await LoadFoldersAsync();
            await OpenByIdAsync(id);
        });
        if (_open?.Role == FolderRole.Owner)
        {
            // Nobody else is in it yet, and that is what it is for.
            await ShowPeopleAsync();
        }
    }

    /// <summary>One that was just made of a folder in the own drive.</summary>
    internal async Task OpenNewAsync(string id)
    {
        await RunAsync(async () =>
        {
            await LoadFoldersAsync();
            await OpenByIdAsync(id);
        });
        if (_open?.FolderId == id)
        {
            await ShowPeopleAsync();
        }
    }

    private async void OnJoinClick(object sender, RoutedEventArgs e)
    {
        var link = new TextBox { PlaceholderText = "https://…/shared#folder…", TextWrapping = TextWrapping.Wrap, MinWidth = 420 };
        AutomationProperties.SetName(link, "Invitation link");
        var dialog = new ContentDialog
        {
            Title = "Paste your invitation link",
            Content = link,
            PrimaryButtonText = "Next",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            IsPrimaryButtonEnabled = false,
            XamlRoot = XamlRoot,
        };
        link.TextChanged += (_, _) => dialog.IsPrimaryButtonEnabled = SharedFolders.Read(link.Text) is not null;
        if (await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary && SharedFolders.Read(link.Text) is var (server, code))
        {
            await JoinAsync(server, code);
        }
    }

    /// <summary>Shows what an invitation is for, and joins if the person wants to.</summary>
    internal async Task JoinAsync(string server, string code)
    {
        if (_vault is not { IsConnected: true })
        {
            return;
        }
        if (!SharedFolders.IsFor(server, _serverUrl!()))
        {
            Tell(InfoBarSeverity.Warning, "This invitation is for another server",
                $"It is for {server}. Sign in there first, then open the link again.");
            return;
        }
        OfferedFolder? offered = null;
        await RunAsync(async () => offered = await _vault.LookAtFolderInvitationAsync(code));
        if (offered is null)
        {
            return;
        }
        var dialog = new ContentDialog
        {
            Title = $"Join \"{offered.Name}\"?",
            Content = new TextBlock
            {
                Text = (offered.Role == FolderRole.Viewer
                        ? "You can look at everything in it and download it."
                        : "You can look at everything in it, and add and change files.") +
                    $"\n\nOthers in the folder will see you as {_vault.SignedInEmail}.",
                TextWrapping = TextWrapping.Wrap,
            },
            PrimaryButtonText = "Join",
            CloseButtonText = "Not now",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = XamlRoot,
        };
        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary)
        {
            return;
        }
        await RunAsync(async () =>
        {
            var id = await _vault.AcceptFolderInvitationAsync(code);
            await LoadFoldersAsync();
            await OpenByIdAsync(id);
        });
    }

    // -------------------------------------------------------------------------
    // One of them
    // -------------------------------------------------------------------------

    /// <summary>Whether what is added with the button for new things belongs here, and not into the own drive.</summary>
    internal bool IsInFolder => Visibility == Visibility.Visible && _open is not null;

    private DriveVaultService? Inside => _open is { } open ? _opened.GetValueOrDefault(open.FolderId) : null;

    private async Task OpenByIdAsync(string id)
    {
        if (_folders.FirstOrDefault(row => row.Folder.FolderId == id) is { } row)
        {
            await OpenAsync(row.Folder);
        }
    }

    private async Task OpenAsync(SharedFolder folder)
    {
        var session = _session;
        if (!_opened.ContainsKey(folder.FolderId))
        {
            var vault = await _vault!.OpenSharedFolderAsync(folder.FolderId);
            if (session != _session || !_opened.TryAdd(folder.FolderId, vault))
            {
                vault.Dispose();
                return;
            }
        }
        ShowOpen(folder);
        await LoadFilesAsync();
    }

    private void ShowOpen(SharedFolder folder)
    {
        CloseFolder();
        _open = folder;
        var (may, mine) = (SharedFolders.MayChange(folder.Role), folder.Role == FolderRole.Owner);
        AddButton.Visibility = TrashItem.Visibility = VisibleIf(may);
        RenameButton.Visibility = MoveButton.Visibility = VersionsButton.Visibility = DeleteButton.Visibility = VisibleIf(may);
        RenameFolderItem.Visibility = VisibleIf(mine);
        LeaveItem.Text = mine ? "Delete this shared folder" : "Leave this shared folder";
        PeopleButton.Content = mine ? "Share" : "People";
        ListPanel.Visibility = Visibility.Collapsed;
        FolderPanel.Visibility = Visibility.Visible;
        ShowPlace(null);
        EmptyText.Visibility = Visibility.Collapsed;
    }

    private void CloseFolder()
    {
        _open = null;
        _inTrash = false;
        _all = [];
        _index = FolderIndex<DriveItemViewModel>.Empty;
        _place = null;
        FilesListView.ItemsSource = null;
        PlaceBar.ItemsSource = null;
        FolderTrash.Clear();
        FolderPanel.Visibility = Visibility.Collapsed;
        ListPanel.Visibility = Visibility.Visible;
    }

    private async Task LoadFilesAsync()
    {
        if (_open is not { } folder || Inside is not { } vault)
        {
            return;
        }
        if (_inTrash)
        {
            await FolderTrash.RefreshAsync();
            return;
        }
        IReadOnlyList<DriveItemViewModel> items;
        try
        {
            items = await vault.ListNodesAsync();
        }
        catch (DriveException.OlderCopy)
        {
            if (!await OlderCopyDialog.AskAsync(XamlRoot))
            {
                throw;
            }
            await vault.AcceptOlderCopyAsync();
            items = await vault.ListNodesAsync();
        }
        if (_open?.FolderId == folder.FolderId)
        {
            ShowFiles(items);
        }
    }

    private void ShowFiles(IReadOnlyList<DriveItemViewModel> items)
    {
        _all = items;
        _index = FolderIndex<DriveItemViewModel>.Build(items, static i => i.NodeId, static i => i.ParentId);
        _lastLoad = DateTimeOffset.UtcNow;
        ShowPlace(_place);
    }

    private void ShowPlace(string? folderId)
    {
        var places = new List<Place>();
        for (var id = folderId; id is not null && places.Count < 100 && _index.Find(id) is { } item; id = item.ParentId)
        {
            places.Insert(0, new Place(2, id, item.Name));
        }
        // It may have been removed by somebody else meanwhile.
        _place = places.Count > 0 ? folderId : null;
        places.Insert(0, new Place(1, null, _open is { } open ? SharedFolders.NameOf(open) : string.Empty));
        places.Insert(0, new Place(0, null, Home));
        if (_inTrash)
        {
            places = [.. places.Take(2), new Place(3, null, "Trash")];
        }
        PlaceBar.ItemsSource = places;

        var selected = Selected.Select(item => item.NodeId).ToHashSet(StringComparer.Ordinal);
        var shown = _index.ChildrenOf(_place)
            .OrderByDescending(item => item.IsDir)
            .ThenBy(item => item.Name, StringComparer.CurrentCultureIgnoreCase)
            .ToList();
        FilesListView.ItemsSource = shown;
        foreach (var item in shown.Where(item => selected.Contains(item.NodeId)))
        {
            FilesListView.SelectedItems.Add(item);
        }
        EmptyText.Text = _open is { } folder && SharedFolders.MayChange(folder.Role)
            ? "Nothing in here yet. Drop files here to add them for everybody."
            : "Nothing in here yet.";
        EmptyText.Visibility = VisibleIf(shown.Count == 0);
        FilesCard.Visibility = VisibleIf(!_inTrash);
        FolderTrash.Visibility = VisibleIf(_inTrash);
        UpdateButtons();
    }

    private async void OnPlaceClicked(BreadcrumbBar sender, BreadcrumbBarItemClickedEventArgs e)
    {
        switch (e.Item)
        {
            case Place { Depth: 0 }:
                CloseFolder();
                await LoadAsync();
                break;
            case Place { Depth: 1 or 2 } place:
                var wasInTrash = _inTrash;
                _inTrash = false;
                ShowPlace(place.FolderId);
                if (wasInTrash)
                {
                    await LoadAsync();
                }
                break;
        }
    }

    private List<DriveItemViewModel> Selected => FilesListView.SelectedItems.OfType<DriveItemViewModel>().ToList();

    private void OnSelectionChanged(object sender, SelectionChangedEventArgs e) => UpdateButtons();

    private void UpdateButtons()
    {
        var selected = Selected;
        SelectionBar.Visibility = VisibleIf(selected.Count > 0 && !_inTrash);
        SelectionBar.IsHitTestVisible = !_busy;
        RenameButton.IsEnabled = selected.Count == 1;
        VersionsButton.IsEnabled = selected is [{ IsDir: false }];
        NewButton.IsEnabled = JoinButton.IsEnabled = !_busy;
        AddButton.IsEnabled = PeopleButton.IsEnabled = MoreButton.IsEnabled = !_busy;
    }

    private void OnFileDoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is DriveItemViewModel item)
        {
            Open(item);
        }
    }

    private void OnFilesKeyDown(object sender, KeyRoutedEventArgs e)
    {
        var (selected, may) = (Selected, _open is { } open && SharedFolders.MayChange(open.Role));
        switch (e.Key)
        {
            case VirtualKey.Enter or VirtualKey.Space when selected.Count == 1:
                Open(selected[0]);
                break;
            case VirtualKey.Delete when may && selected.Count > 0:
                OnDeleteClick(sender, e);
                break;
            case VirtualKey.F2 when may && selected.Count == 1:
                OnRenameClick(sender, e);
                break;
            case VirtualKey.F5:
                OnRefreshClick(sender, e);
                break;
            case VirtualKey.Back when _place is not null:
                ShowPlace(_index.Find(_place)?.ParentId);
                break;
            default:
                return;
        }
        e.Handled = true;
    }

    private async void Open(DriveItemViewModel item)
    {
        if (item.IsDir)
        {
            FilesListView.SelectedItems.Clear();
            ShowPlace(item.NodeId);
        }
        else if (Inside is { } vault)
        {
            await PreviewDialog.OpenAsync(vault, _index.ChildrenOf(_place).Where(each => !each.IsDir), item.NodeId, XamlRoot);
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await LoadAsync();

    // -------------------------------------------------------------------------
    // Files
    // -------------------------------------------------------------------------

    private async void OnUploadClick(object sender, RoutedEventArgs e) => await RunAsync(async () =>
    {
        var picker = new FileOpenPicker(_window);
        picker.FileTypeFilter.Add("*");
        Upload((await picker.PickMultipleFilesAsync()).Select(file => file.Path).ToList());
    });

    private async void OnUploadFolderClick(object sender, RoutedEventArgs e) => await RunAsync(async () =>
    {
        if ((await new FolderPicker(_window).PickSingleFolderAsync())?.Path is { } path)
        {
            Upload([path]);
        }
    });

    private void OnDragOver(object sender, DragEventArgs e)
    {
        if (!_inTrash && _open is { } open && SharedFolders.MayChange(open.Role) && e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = $"Add to {SharedFolders.NameOf(open)}";
        }
    }

    private async void OnDrop(object sender, DragEventArgs e)
    {
        if (!_inTrash && _open is { } open && SharedFolders.MayChange(open.Role) && e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            await RunAsync(async () =>
            {
                var items = await e.DataView.GetStorageItemsAsync();
                Upload(items.Select(item => item.Path).Where(path => path.Length > 0).ToList());
            });
        }
    }

    internal void Upload(IReadOnlyList<string> paths)
    {
        if (paths.Count == 0 || !MayAdd())
        {
            return;
        }
        if (Inside is { } vault)
        {
            _transfers?.EnqueueUploadPaths(paths, _place, _index.ChildrenOf(_place).Select(item => item.Name), vault);
        }
    }

    /// <summary>Shows what was uploaded. Not after each of many files, which would take longer than sending them.</summary>
    internal async Task OnUploadedAsync()
    {
        if (_open is null || _busy || Visibility != Visibility.Visible ||
            (_transfers?.IsBusy == true && DateTimeOffset.UtcNow - _lastLoad < TimeSpan.FromSeconds(5)))
        {
            return;
        }
        await RunAsync(LoadFilesAsync);
    }

    private bool MayAdd()
    {
        if (_open is { } open && SharedFolders.MayChange(open.Role) && !_inTrash)
        {
            return true;
        }
        Tell(InfoBarSeverity.Informational, "Nothing can be added here", _inTrash
            ? "This is the trash. Go back to the folder first."
            : "You can look at what is in this folder and download it. Its owner can let you add files, too.");
        return false;
    }

    private async void OnNewSubfolderClick(object sender, RoutedEventArgs e) => await AddFolderAsync();

    internal async Task AddFolderAsync()
    {
        if (!MayAdd())
        {
            return;
        }
        var parent = _place;
        if (await AskNameAsync("New folder", "Create", "Untitled folder") is { } name)
        {
            await ChangeAsync(vault => vault.CreateFolderAsync(name, parent));
        }
    }

    private async void OnRenameClick(object sender, RoutedEventArgs e)
    {
        if (Selected is [var item] && await AskNameAsync("Rename", "Rename", item.Name) is { } name && name != item.Name)
        {
            await ChangeAsync(vault => vault.RenameAsync(item, name));
        }
    }

    private async void OnMoveClick(object sender, RoutedEventArgs e)
    {
        var items = Selected;
        if (items.Count == 0)
        {
            return;
        }
        var dialog = new MoveDialog(_all, items, _place) { XamlRoot = XamlRoot };
        await DialogForm.AskAsync(dialog, XamlRoot, dialog.ProblemBar, dialog.BusyBar, dialog.CheckDestination, () =>
            ChangeAsync(async vault =>
            {
                foreach (var item in items)
                {
                    await vault.MoveAsync(item, dialog.SelectedFolderId);
                }
            }));
    }

    private async void OnVersionsClick(object sender, RoutedEventArgs e)
    {
        if (Selected is [{ IsDir: false } file] && Inside is { } vault &&
            await DialogForm.ShowAsync(new VersionsDialog(vault, file.NodeId, file.Name) { XamlRoot = XamlRoot }) == ContentDialogResult.Primary)
        {
            await LoadAsync();
        }
    }

    private async void OnDeleteClick(object sender, RoutedEventArgs e)
    {
        var items = Selected;
        // No question first: everything can be brought back from the trash of the folder.
        await ChangeAsync(async vault =>
        {
            foreach (var item in items)
            {
                await vault.DeleteNodeAsync(item.NodeId);
            }
        });
    }

    private async void OnDownloadClick(object sender, RoutedEventArgs e)
    {
        if (Selected is { Count: > 0 } items && Inside is { } vault)
        {
            await DownloadDialog.StartAsync(_window, XamlRoot, vault, _all, items, () => _sessionEnded?.Invoke());
        }
    }

    /// <summary>The same place in the folder that this shared folder has in File Explorer.</summary>
    private async void OnExplorerClick(object sender, RoutedEventArgs e)
    {
        if (_open is not { } open)
        {
            return;
        }
        var within = _index.Find(_place ?? string.Empty)?.Path;
        var (opened, why) = await Task.Run(() =>
        {
            var status = SyncStatusService.IsRunning() ? SyncStatusService.Read()?.Shared?.FirstOrDefault(one => one.Id == open.FolderId) : null;
            if (status?.Folder is not { } root || !Directory.Exists(root))
            {
                return (false, status?.Message);
            }
            var path = within is null ? null : LocalPath.For(root, within);
            try
            {
                Process.Start(new ProcessStartInfo(Directory.Exists(path) ? path : root) { UseShellExecute = true })?.Dispose();
                return (true, null);
            }
            catch (Exception ex) when (ex is Win32Exception or IOException)
            {
                return (false, null);
            }
        });
        if (!opened)
        {
            Tell(InfoBarSeverity.Warning, "It is not in File Explorer yet", why ?? "It appears there a moment after you join. Try again shortly.");
        }
    }

    private async void OnTrashClick(object sender, RoutedEventArgs e)
    {
        if (_open is { } open && Inside is { } vault)
        {
            FolderTrash.Initialize(vault, () => _sessionEnded?.Invoke());
            // What an editor deletes, the owner can still bring back.
            FolderTrash.OnlyRestores(open.Role != FolderRole.Owner);
            _inTrash = true;
            ShowPlace(null);
            await LoadAsync();
        }
    }

    // -------------------------------------------------------------------------
    // The folder itself
    // -------------------------------------------------------------------------

    private async void OnPeopleClick(object sender, RoutedEventArgs e) => await ShowPeopleAsync();

    private async Task ShowPeopleAsync()
    {
        if (_open is { } open && _vault is not null)
        {
            await DialogForm.ShowAsync(new FolderPeopleDialog(
                _vault.PeopleOf(open.FolderId), SharedFolders.NameOf(open), open.Role == FolderRole.Owner) { XamlRoot = XamlRoot });
        }
    }

    private async void OnRenameFolderClick(object sender, RoutedEventArgs e)
    {
        if (_open is { } open && await AskNameAsync("Rename shared folder", "Rename", SharedFolders.NameOf(open)) is { } name)
        {
            await RunAsync(async () =>
            {
                await _vault!.RenameSharedFolderAsync(open.FolderId, name);
                await LoadFoldersAsync();
                if (_open?.FolderId == open.FolderId)
                {
                    _open = _folders.FirstOrDefault(row => row.Folder.FolderId == open.FolderId)?.Folder ?? open;
                    ShowPlace(_place);
                }
            });
        }
    }

    private async void OnLeaveClick(object sender, RoutedEventArgs e)
    {
        if (_open is not { } open)
        {
            return;
        }
        var (name, mine) = (SharedFolders.NameOf(open), open.Role == FolderRole.Owner);
        var dialog = new ContentDialog
        {
            Title = mine ? $"Delete \"{name}\" for everybody?" : $"Leave \"{name}\"?",
            Content = new TextBlock
            {
                Text = mine
                    ? "Everything in it is deleted for good, for everybody in it. This cannot be undone. Download first what somebody still needs."
                    : "You will not see it any more. To come back, you need a new invitation. What you added stays in the folder.",
                TextWrapping = TextWrapping.Wrap,
            },
            PrimaryButtonText = mine ? "Delete for good" : "Leave",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
        };
        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary)
        {
            return;
        }
        await RunAsync(async () =>
        {
            await (mine ? _vault!.DeleteSharedFolderAsync(open.FolderId) : _vault!.LeaveSharedFolderAsync(open.FolderId));
            Forget(open);
            await LoadFoldersAsync();
        });
    }

    private void Forget(SharedFolder folder)
    {
        if (_opened.Remove(folder.FolderId, out var vault))
        {
            vault.Dispose();
        }
        CloseFolder();
    }

    // -------------------------------------------------------------------------

    /// <summary>Changes something in the open folder and shows it.</summary>
    private Task ChangeAsync(Func<DriveVaultService, Task> change) => RunAsync(async () =>
    {
        if (Inside is not { } vault)
        {
            return;
        }
        try
        {
            await change(vault);
        }
        finally
        {
            // Also after a failure halfway, to show what is there now.
            await LoadFilesAsync();
        }
    });

    private async Task RunAsync(Func<Task> action)
    {
        if (_vault is not { IsConnected: true } || _busy)
        {
            return;
        }
        var session = _session;
        SetBusy(true);
        PageStatus.IsOpen = false;
        try
        {
            await action();
        }
        catch (Exception) when (session != _session)
        {
            // Of somebody who has signed out.
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.Other, OfflineOperation.VaultRequest, ex);
            Tell(InfoBarSeverity.Error, "That did not work", ErrorText.FormatError(ex));
            await CloseIfGoneAsync(ex, session);
        }
        finally
        {
            if (session == _session)
            {
                SetBusy(false);
            }
        }
    }

    /// <summary>Somebody else may have deleted the folder, or taken this person out of it.</summary>
    private async Task CloseIfGoneAsync(Exception problem, int session)
    {
        if (problem is not DriveException.NotFound || _open is not { } open)
        {
            return;
        }
        try
        {
            var folders = await _vault!.ListSharedFoldersAsync();
            if (session == _session && folders.All(folder => folder.FolderId != open.FolderId))
            {
                Forget(open);
                ShowFolders(folders);
            }
        }
        catch (Exception)
        {
            // What was wrong is on the screen already.
        }
    }

    private void SetBusy(bool busy)
    {
        _busy = busy;
        ListRing.IsActive = FolderRing.IsActive = busy;
        UpdateButtons();
    }

    private async Task<string?> AskNameAsync(string title, string action, string name)
    {
        var box = new TextBox { Text = name, MinWidth = 340, MaxLength = 100 };
        AutomationProperties.SetName(box, title);
        var dialog = new ContentDialog
        {
            Title = title,
            Content = box,
            PrimaryButtonText = action,
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            IsPrimaryButtonEnabled = name.Length > 0,
            XamlRoot = XamlRoot,
        };
        box.Loaded += (_, _) =>
        {
            box.Focus(FocusState.Programmatic);
            // The ending of a file name stays, as in File Explorer.
            var stem = Path.GetFileNameWithoutExtension(name).Length;
            box.Select(0, stem > 0 ? stem : name.Length);
        };
        box.TextChanged += (_, _) => dialog.IsPrimaryButtonEnabled = box.Text.Trim().Length > 0;
        return await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary ? box.Text.Trim() : null;
    }

    private void Tell(InfoBarSeverity severity, string title, string message)
    {
        PageStatus.Severity = severity;
        PageStatus.Title = title;
        PageStatus.Message = message;
        PageStatus.IsOpen = true;
    }

    private static Visibility VisibleIf(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

    // -------------------------------------------------------------------------
    // Pictures without a server
    // -------------------------------------------------------------------------

    internal void ShowSample(string name, IReadOnlyList<DriveItemViewModel> files)
    {
        if (name == "shared-empty")
        {
            ShowFolders([]);
            return;
        }
        SharedFolder Folder(string id, string title, FolderRole role, ulong members, ulong bytes) => new(id, title, role, members, bytes, 0, null);
        var family = Folder("1", "Family", FolderRole.Owner, 4, 18_400_000_000);
        ShowFolders([family, Folder("2", "House move", FolderRole.Editor, 3, 412_000_000), Folder("3", "Choir", FolderRole.Viewer, 27, 2_900_000_000)]);
        if (name is "shared-folder" or "shared-people")
        {
            ShowOpen(family);
            ShowFiles(files);
        }
        if (name == "shared-people")
        {
            _ = DialogForm.ShowAsync(new FolderPeopleDialog(new SamplePeople(), "Family", true) { XamlRoot = XamlRoot });
        }
    }

    private sealed class SamplePeople : ISharedFolderPeople
    {
        public Task<IReadOnlyList<FolderMember>> MembersAsync() => Task.FromResult<IReadOnlyList<FolderMember>>(
        [
            new("1", "anna", FolderRole.Owner, 0, true, null),
            new("2", "ben", FolderRole.Editor, 0, false, null),
            new("3", "mia", FolderRole.Viewer, 0, false, null),
        ]);

        public Task<IReadOnlyList<OpenFolderInvite>> InvitesAsync() => Task.FromResult<IReadOnlyList<OpenFolderInvite>>(
            [new("1", FolderRole.Editor, DateTimeOffset.Now.AddDays(7).ToUnixTimeMilliseconds())]);

        public Task<FolderInvitation> InviteAsync(FolderRole role) => Task.FromResult(new FolderInvitation(
            "1", $"https://drive.example.com/shared#folder.{new string('0', 32)}.{new string('A', 43)}", role, 0));

        public Task TakeBackAsync(string inviteId) => Task.CompletedTask;

        public Task ChangeAsync(string memberId, FolderRole role) => Task.CompletedTask;

        public Task RemoveAsync(string memberId, bool endInvites) => Task.CompletedTask;

        public Task<string?> ProblemAsync() => Task.FromResult<string?>(null);
    }
}
