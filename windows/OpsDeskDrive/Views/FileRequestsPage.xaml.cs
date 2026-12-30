using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

public sealed record FileRequestRowViewModel(
    string RequestId,
    string FolderId,
    string FolderLabel,
    ulong MaxFileBytes,
    uint MaxFiles,
    long? ExpiresAt,
    long Created,
    ulong UploadsReceived,
    ulong UploadsPending,
    string? Link,
    bool TurnedOff)
{
    public string LimitsLabel =>
        $"Up to {PresentationFormat.FormatBytes(MaxFileBytes)} per file, " +
        (MaxFiles == 1 ? "1 file" : $"{MaxFiles:N0} files");

    public string ReceivedLabel
    {
        get
        {
            if (UploadsReceived == 0)
            {
                return "No files received yet";
            }
            var received = UploadsReceived == 1 ? "1 file received" : $"{UploadsReceived:N0} files received";
            if (UploadsPending == 0)
            {
                return received;
            }
            var pending = UploadsPending == 1 ? "1 ready to collect" : $"{UploadsPending:N0} ready to collect";
            return $"{received} · {pending}";
        }
    }

    public string DatesLabel
    {
        get
        {
            var created = DateTimeOffset.FromUnixTimeSeconds(Created)
                .ToLocalTime()
                .ToString("yyyy-MM-dd HH:mm");
            var expires = ExpiresAt is null
                ? "No end date"
                : "Ends " + DateTimeOffset.FromUnixTimeSeconds(ExpiresAt.Value)
                    .ToLocalTime()
                    .ToString("yyyy-MM-dd HH:mm");
            return $"Created {created} · {expires}";
        }
    }

    public string CollectLabel => UploadsPending switch
    {
        0 => "Collect",
        1 => "Collect 1 file",
        _ => $"Collect {UploadsPending:N0} files",
    };

    public bool HasPending => UploadsPending > 0;

    public Visibility CopyVisibility =>
        !TurnedOff && Link is not null ? Visibility.Visible : Visibility.Collapsed;

    public Visibility TurnOffVisibility => TurnedOff ? Visibility.Collapsed : Visibility.Visible;

    public Visibility TurnedOffVisibility => TurnedOff ? Visibility.Visible : Visibility.Collapsed;
}

public sealed record CollectedFileRowViewModel(string Name, string FolderName, ulong SizeBytes)
{
    public string Details => $"Saved in {FolderName}";

    public string SizeLabel => PresentationFormat.FormatBytes(SizeBytes);
}

public sealed partial class FileRequestsPage : UserControl
{
    private readonly ObservableCollection<FileRequestRowViewModel> _requests = new();
    private readonly ObservableCollection<CollectedFileRowViewModel> _collected = new();
    private readonly Dictionary<string, string> _knownLinks = new(StringComparer.Ordinal);
    private readonly Dictionary<string, FileRequestRowViewModel> _turnedOff = new(StringComparer.Ordinal);
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loading;
    private bool _busy;

    public FileRequestsPage()
    {
        InitializeComponent();
        RequestsListView.ItemsSource = _requests;
        CollectedListView.ItemsSource = _collected;
        UpdateEmptyState();
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    /// <summary>Nothing from the last account may stay visible after signing out.</summary>
    public void ResetSession()
    {
        _busy = false;
        _loading = false;
        _knownLinks.Clear();
        _turnedOff.Clear();
        _collected.Clear();
        _requests.Clear();
        CollectedCard.Visibility = Visibility.Collapsed;
        PageStatus.IsOpen = false;
        UpdateEmptyState();
        UpdateBusy();
    }

    public async Task LoadAsync()
    {
        if (_vault is null || _loading || _busy)
        {
            return;
        }
        _collected.Clear();
        CollectedCard.Visibility = Visibility.Collapsed;
        await RefreshRequestsAsync(clearMessage: true);
    }

    private async Task RefreshRequestsAsync(bool clearMessage)
    {
        if (_vault is null)
        {
            return;
        }

        _loading = true;
        UpdateBusy();
        if (clearMessage)
        {
            PageStatus.IsOpen = false;
        }
        try
        {
            await LoadRequestsInternalAsync();
        }
        catch (Exception ex)
        {
            ShowError("Could not load file requests", ex);
        }
        finally
        {
            _loading = false;
            UpdateBusy();
        }
    }

    private async Task LoadRequestsInternalAsync()
    {
        if (_vault is null)
        {
            return;
        }

        var nodes = await _vault.ListNodesAsync();
        var folderNames = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var node in nodes)
        {
            if (node.IsDir)
            {
                folderNames[node.NodeId] = node.Name;
            }
        }

        var requests = await _vault.ListFileRequestsAsync();
        var rows = new List<FileRequestRowViewModel>();
        foreach (var request in requests)
        {
            // The server knows about it from version 1.0.1 on.
            if (request.Ended)
            {
                _turnedOff.Remove(request.RequestId);
            }
            else if (_turnedOff.ContainsKey(request.RequestId))
            {
                continue;
            }

            var folderName = folderNames.TryGetValue(request.FolderId, out var name)
                ? name
                : "Folder unavailable";
            string? link = null;
            if (request.Ended)
            {
                // Nobody can use it any more.
            }
            else if (_knownLinks.TryGetValue(request.RequestId, out var known))
            {
                link = known;
            }
            else
            {
                link = await _vault.GetFileRequestLinkAsync(request.RequestId);
                if (link is not null)
                {
                    _knownLinks[request.RequestId] = link;
                }
            }

            rows.Add(new FileRequestRowViewModel(
                request.RequestId,
                request.FolderId,
                folderName,
                request.MaxFileBytes,
                request.MaxFiles,
                request.ExpiresAt,
                request.Created,
                request.UploadsReceived,
                request.UploadsPending,
                link,
                request.Ended));
        }

        // Servers before version 1.0.1 leave out a link that was turned off, but files already sent can
        // still be collected by its id while this page holds it.
        rows.AddRange(_turnedOff.Values);

        _requests.Clear();
        foreach (var row in rows)
        {
            _requests.Add(row);
        }
        UpdateEmptyState();
    }

    private async void OnNewRequestClick(object sender, RoutedEventArgs e)
    {
        var vault = _vault;
        if (vault is null || _busy || _loading)
        {
            return;
        }

        _busy = true;
        UpdateBusy();
        IReadOnlyList<DriveItemViewModel> folders;
        try
        {
            var nodes = await vault.ListNodesAsync();
            folders = nodes.Where(node => node.IsDir).ToList();
        }
        catch (Exception ex)
        {
            _busy = false;
            UpdateBusy();
            ShowError("Could not load folders", ex);
            return;
        }
        _busy = false;
        UpdateBusy();

        var dialog = new CreateFileRequestDialog(vault, folders) { XamlRoot = XamlRoot };
        await DialogForm.ShowAsync(dialog);
        if (dialog.Created is null)
        {
            return;
        }

        _knownLinks[dialog.Created.RequestId] = dialog.Created.Url;
        await RefreshRequestsAsync(clearMessage: true);
        if (!PageStatus.IsOpen || PageStatus.Severity != InfoBarSeverity.Error)
        {
            SetStatus(
                InfoBarSeverity.Success,
                "File request created",
                "Choose Copy link to share it again.");
        }
    }

    private void OnCopyLinkClick(object sender, RoutedEventArgs e)
    {
        if ((sender as FrameworkElement)?.DataContext is not FileRequestRowViewModel row ||
            string.IsNullOrEmpty(row.Link))
        {
            return;
        }

        try
        {
            var package = new DataPackage();
            package.SetText(row.Link);
            Clipboard.SetContent(package);
            SetStatus(
                InfoBarSeverity.Success,
                "Link copied",
                "Send it to anyone who should send you files.");
        }
        catch
        {
            // Another program can hold the clipboard for a moment.
            SetStatus(InfoBarSeverity.Warning, "Copy the link by hand", row.Link);
        }
    }

    private async void OnCollectClick(object sender, RoutedEventArgs e)
    {
        var vault = _vault;
        if (vault is null || _busy || _loading)
        {
            return;
        }
        if ((sender as FrameworkElement)?.DataContext is not FileRequestRowViewModel row ||
            !row.HasPending)
        {
            return;
        }

        IReadOnlyList<string> unreadable = [];
        await RunBusyAsync(
            "Collecting files",
            "Checking and saving the files sent with this link.",
            "Could not collect files",
            async () =>
            {
                (var received, unreadable) = await vault.FetchFileRequestUploadsAsync(row.RequestId);
                if (received.Count == 0 && unreadable.Count > 0)
                {
                    SetStatus(
                        InfoBarSeverity.Warning,
                        "Nothing could be collected",
                        "What was sent with this link is damaged and cannot be opened.");
                }
                else if (received.Count == 0)
                {
                    SetStatus(
                        InfoBarSeverity.Informational,
                        "No new files",
                        "Nothing was waiting to be collected for this link.");
                }
                else
                {
                    AppEventLog.Current.LogFileRequestChanged(FileRequestAction.Collected, received.Count);
                    string Place(ReceivedFileViewModel file) =>
                        file.FolderId.Length > 0 ? row.FolderLabel : "My files, as its folder is gone";
                    _collected.Clear();
                    foreach (var file in received)
                    {
                        _collected.Add(new CollectedFileRowViewModel(
                            file.Name,
                            Place(file),
                            file.SizeBytes));
                    }
                    CollectedHeader.Text = received.Count == 1
                        ? "1 file collected"
                        : $"{received.Count:N0} files collected";
                    CollectedCard.Visibility = Visibility.Visible;
                    var names = string.Join(", ", received.Take(3).Select(file => file.Name));
                    if (received.Count > 3)
                    {
                        names += ", ...";
                    }
                    SetStatus(
                        InfoBarSeverity.Success,
                        "Files collected",
                        $"{names} saved in {Place(received[0])}.");
                }

                if (row.TurnedOff)
                {
                    _turnedOff.Remove(row.RequestId);
                }

                try
                {
                    await LoadRequestsInternalAsync();
                }
                catch (Exception ex) when (!DriveVaultService.IsUnauthorized(ex))
                {
                    SetStatus(
                        InfoBarSeverity.Warning,
                        received.Count > 0 ? "Files collected" : "Could not refresh",
                        "The list could not be updated. Choose Refresh to try again.");
                }
            });
        if (unreadable.Count > 0)
        {
            await OfferRemovalAsync(vault, row.RequestId, unreadable);
        }
    }

    /// <summary>Damaged files would stay in the list for ever, and the request with them.</summary>
    private async Task OfferRemovalAsync(DriveVaultService vault, string requestId, IReadOnlyList<string> unreadable)
    {
        if (!IsLoaded || !ReferenceEquals(vault, _vault))
        {
            return;
        }

        var one = unreadable.Count == 1;
        var confirm = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = one ? "1 file cannot be opened" : $"{unreadable.Count:N0} files cannot be opened",
            Content = new TextBlock
            {
                Text = one
                    ? "It is damaged, so nothing in it can be read. Ask whoever sent it to send it again. " +
                      "Until you remove it, it waits in this list."
                    : "They are damaged, so nothing in them can be read. Ask whoever sent them to send them again. " +
                      "Until you remove them, they wait in this list.",
                TextWrapping = TextWrapping.Wrap,
            },
            PrimaryButtonText = "Remove",
            CloseButtonText = "Keep",
            DefaultButton = ContentDialogButton.Close,
        };
        if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync(
            one ? "Removing the damaged file" : "Removing the damaged files",
            "The server no longer has to keep what cannot be opened.",
            "Could not remove them",
            async () =>
            {
                await vault.RemoveUnreadableUploadsAsync(requestId, unreadable);
                _turnedOff.Remove(requestId);
                await LoadRequestsInternalAsync();
                SetStatus(
                    InfoBarSeverity.Success,
                    one ? "Damaged file removed" : "Damaged files removed",
                    one ? "Ask for it to be sent again if you still need it." : "Ask for them to be sent again if you still need them.");
            });
    }

    private async void OnTurnOffClick(object sender, RoutedEventArgs e)
    {
        var vault = _vault;
        if (vault is null || _busy || _loading)
        {
            return;
        }
        if ((sender as FrameworkElement)?.DataContext is not FileRequestRowViewModel row ||
            row.TurnedOff)
        {
            return;
        }

        var message = row.HasPending
            ? row.UploadsPending == 1
                ? "The link will stop accepting new files. 1 file is already waiting; you can still collect it here."
                : $"The link will stop accepting new files. {row.UploadsPending:N0} files are already waiting; you can still collect them here."
            : "The link will stop accepting new files. Files already sent can still be collected.";
        var confirm = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = "Turn off this file request?",
            Content = new TextBlock { Text = message, TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = "Turn off",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
        };
        if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync(
            "Turning off link",
            "Stopping new files for this link.",
            "Could not turn off link",
            async () =>
            {
                await vault.DisableFileRequestAsync(row.RequestId);
                AppEventLog.Current.LogFileRequestChanged(FileRequestAction.Removed, 1);
                _knownLinks.Remove(row.RequestId);
                var preserved = row.UploadsPending > 0
                    ? row with { Link = null, TurnedOff = true }
                    : null;
                if (preserved is not null)
                {
                    _turnedOff[row.RequestId] = preserved;
                }
                var index = _requests.IndexOf(row);
                if (preserved is not null && index >= 0)
                {
                    _requests[index] = preserved;
                }
                else if (index >= 0)
                {
                    _requests.RemoveAt(index);
                }
                UpdateEmptyState();

                try
                {
                    await LoadRequestsInternalAsync();
                }
                catch (Exception ex) when (!DriveVaultService.IsUnauthorized(ex))
                {
                    // The local row already shows the link is off; Refresh can update counts later.
                }

                SetStatus(
                    InfoBarSeverity.Success,
                    "Link turned off",
                    preserved is not null
                        ? "No new files can be sent. Files already sent are still ready to collect."
                        : "The link no longer accepts files.");
            });
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await RefreshRequestsAsync(clearMessage: true);
    }

    private async Task RunBusyAsync(
        string busyTitle,
        string busyMessage,
        string errorTitle,
        Func<Task> action)
    {
        if (_busy)
        {
            return;
        }

        _busy = true;
        UpdateBusy();
        SetStatus(InfoBarSeverity.Informational, busyTitle, busyMessage);
        try
        {
            await action();
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.FileRequest, OfflineOperation.VaultRequest, ex);
            SetStatus(InfoBarSeverity.Error, errorTitle, ErrorText.FormatError(ex));
        }
        finally
        {
            _busy = false;
            UpdateBusy();
        }
    }

    private void UpdateBusy()
    {
        var busy = _loading || _busy;
        BusyRing.IsActive = busy;
        BusyRing.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
        BusyBar.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
        var ready = !busy && _vault is { IsConnected: true };
        NewRequestButton.IsEnabled = ready;
        RefreshButton.IsEnabled = ready;
        RequestsListView.IsEnabled = !busy;
    }

    private void UpdateEmptyState()
    {
        var any = _requests.Count > 0;
        EmptyState.Visibility = any ? Visibility.Collapsed : Visibility.Visible;
        RequestsListView.Visibility = any ? Visibility.Visible : Visibility.Collapsed;
    }

    private void ShowError(string title, Exception ex)
    {
        if (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
            return;
        }
        AppEventLog.LogActionErrorOrOffline(AppAction.FileRequest, OfflineOperation.VaultRequest, ex);
        SetStatus(InfoBarSeverity.Error, title, ErrorText.FormatError(ex));
    }

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        PageStatus.Severity = severity;
        PageStatus.Title = title;
        PageStatus.Message = message;
        PageStatus.IsOpen = true;
    }
}
