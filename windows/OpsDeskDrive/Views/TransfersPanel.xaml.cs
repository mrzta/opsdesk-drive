using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Data;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views
{
    public sealed class BoolToVisibilityConverter : IValueConverter
    {
        public object Convert(object value, Type targetType, object parameter, string language) =>
            value is true ? Visibility.Visible : Visibility.Collapsed;

        public object ConvertBack(object value, Type targetType, object parameter, string language) =>
            throw new NotSupportedException();
    }

    /// <summary>The bottom-right transfer queue, including its progress, cancel, retry and clear actions.</summary>
    public sealed partial class TransfersPanel : UserControl
    {
        private readonly object _folderGate = new();
        private readonly List<Task> _folderTasks = new();
        private DriveVaultService? _vault;
        private TransferService? _service;
        private Action? _sessionEnded;
        private Action<TransferItem>? _transferFinished;
        private CancellationTokenSource? _folderCts;
        private Task? _stopTask;
        private bool _accepting;

        public TransfersPanel()
        {
            InitializeComponent();
        }

        public bool IsBusy
        {
            get
            {
                if (_service?.HasActiveTransfers == true)
                {
                    return true;
                }
                lock (_folderGate)
                {
                    return _folderTasks.Any(task => !task.IsCompleted);
                }
            }
        }

        public void Initialize(
            DriveVaultService vault,
            Action sessionEnded,
            Action<TransferItem>? transferFinished = null)
        {
            _vault = vault;
            _sessionEnded = sessionEnded;
            _transferFinished = transferFinished;
            _service = new TransferService(
                Post,
                async (request, progress, token) => (await (request.Drive as DriveVaultService ?? vault).UploadFileWithProgressAsync(
                    request.LocalPath,
                    request.FileName,
                    request.MimeType,
                    request.ParentId,
                    request.Resume,
                    progress,
                    token).ConfigureAwait(false)).Replaced,
                (request, progress, token) => vault.DownloadFileWithProgressAsync(
                    request.NodeId,
                    request.DestinationPath,
                    progress,
                    token),
                ErrorText.FormatError,
                DriveVaultService.IsUnauthorized,
                sessionEnded,
                (direction, ex) => AppEventLog.LogActionErrorOrOffline(
                    direction == TransferDirection.Upload ? AppAction.Upload : AppAction.Download,
                    OfflineOperation.Transfer,
                    ex));
            _service.Changed += UpdateSummary;
            _service.TransferFinished += OnTransferFinished;
            TransferList.ItemsSource = _service.Items;
            _accepting = true;
            UpdateSummary();
        }

        /// <param name="there">The names that the folder in the drive holds already.</param>
        /// <param name="drive">A shared folder, if it goes into one.</param>
        public void EnqueueUploadPaths(
            IReadOnlyList<string> paths, string? parentId, IEnumerable<string> there, DriveVaultService? drive = null)
        {
            if (!_accepting || _vault is not { IsConnected: true } || _service is null)
            {
                return;
            }

            _folderCts ??= new CancellationTokenSource();
            var files = new List<string>();
            foreach (var path in paths)
            {
                if (Directory.Exists(path))
                {
                    TrackFolderTask(UploadFolderAsync(path, parentId, drive, _folderCts.Token));
                }
                else
                {
                    files.Add(path);
                }
            }
            // From several folders, as search results are, some can have the same name.
            var names = UploadNames.Distinct(files.Select(NameOf).ToList(), there);
            for (var index = 0; index < files.Count; index++)
            {
                EnqueueUploadFile(files[index], names[index], parentId, drive);
            }
        }

        private static string NameOf(string path)
        {
            var name = Path.GetFileName(path.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar));
            return string.IsNullOrEmpty(name) ? path : name;
        }

        public void EnqueueDownload(string nodeId, string fileName, string destinationPath)
        {
            if (!_accepting || _vault is not { IsConnected: true } || _service is null)
            {
                return;
            }
            _service.EnqueueDownload(new TransferDownloadRequest(nodeId, fileName, destinationPath));
        }

        public void StopAll() => _ = StopAllAsync();

        public Task StopAllAsync()
        {
            if (_stopTask is { IsCompleted: false })
            {
                return _stopTask;
            }
            _stopTask = StopAllCoreAsync();
            return _stopTask;
        }

        private async Task StopAllCoreAsync()
        {
            _accepting = false;
            _folderCts?.Cancel();

            List<Task> folderTasks;
            lock (_folderGate)
            {
                folderTasks = _folderTasks.ToList();
            }

            if (_service is not null)
            {
                await _service.StopAllAsync(clear: true);
            }

            try
            {
                await Task.WhenAll(folderTasks);
            }
            catch
            {
                // Cancelled or failed folder preparation must not block sign-out.
            }

            _folderCts?.Dispose();
            _folderCts = null;
            lock (_folderGate)
            {
                _folderTasks.Clear();
            }
            _accepting = true;
        }

        private void EnqueueUploadFile(string path, string name, string? parentId, DriveVaultService? drive)
        {
            if (!_accepting || _vault is not { IsConnected: true } || _service is null)
            {
                return;
            }
            _service.EnqueueUpload(new TransferUploadRequest(path, name, string.Empty, parentId, Resume: true, drive));
        }

        private void TrackFolderTask(Task task)
        {
            lock (_folderGate)
            {
                _folderTasks.Add(task);
            }
            _ = task.ContinueWith(
                finished =>
                {
                    lock (_folderGate)
                    {
                        _folderTasks.Remove(finished);
                    }
                },
                CancellationToken.None,
                TaskContinuationOptions.ExecuteSynchronously,
                TaskScheduler.Default);
        }

        private async Task UploadFolderAsync(
            string path, string? parentId, DriveVaultService? drive, CancellationToken cancellationToken)
        {
            if (_vault is null || _service is null)
            {
                return;
            }

            var name = NameOf(path);

            try
            {
                cancellationToken.ThrowIfCancellationRequested();
                if (File.GetAttributes(path).HasFlag(FileAttributes.ReparsePoint))
                {
                    AppEventLog.Current.LogFileSkipped(FileSkipReason.ReparsePoint);
                    _service.ReportProblem(
                        name,
                        TransferDirection.Upload,
                        "It is a link to another folder, so it was not uploaded.");
                    return;
                }

                var folderId = await (drive ?? _vault).CreateFolderAsync(name, parentId);
                cancellationToken.ThrowIfCancellationRequested();
                var entries = await Task.Run(
                    () => Directory.GetFileSystemEntries(path),
                    cancellationToken);

                foreach (var entry in entries)
                {
                    cancellationToken.ThrowIfCancellationRequested();
                    if (Directory.Exists(entry))
                    {
                        await UploadFolderAsync(entry, folderId, drive, cancellationToken);
                    }
                    else
                    {
                        cancellationToken.ThrowIfCancellationRequested();
                        EnqueueUploadFile(entry, NameOf(entry), folderId, drive);
                    }
                }
            }
            catch (OperationCanceledException)
            {
                // Sign-out or window close cancels folder preparation.
            }
            catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
            }
            catch (Exception ex)
            {
                AppEventLog.LogActionErrorOrOffline(AppAction.Upload, OfflineOperation.Transfer, ex);
                _service.ReportProblem(name, TransferDirection.Upload, ErrorText.FormatError(ex));
            }
        }

        private void OnTransferFinished(TransferItem item)
        {
            var succeeded = item.State == TransferState.Completed ? 1 : 0;
            var failed = item.State == TransferState.Failed ? 1 : 0;
            var canceled = item.State == TransferState.Canceled ? 1 : 0;
            if (item.Direction == TransferDirection.Upload)
            {
                AppEventLog.Current.LogUploadsFinished(succeeded, failed, canceled, 0);
            }
            else
            {
                AppEventLog.Current.LogDownloadsFinished(succeeded, failed, canceled, 0);
            }
            _transferFinished?.Invoke(item);
        }

        private void UpdateSummary()
        {
            if (_service is null)
            {
                return;
            }

            var items = _service.Items;
            var running = items.Count(item => item.State == TransferState.Running);
            var waiting = items.Count(item => item.State == TransferState.Queued);
            var finished = items.Count(item => item.IsFinished);

            // It lies over the page, so it is only there when it has something to show.
            Visibility = items.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
            TransferList.Visibility = items.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
            EmptyStateText.Visibility = items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
            ClearFinishedButton.Visibility = finished > 0 ? Visibility.Visible : Visibility.Collapsed;
            ClearFinishedButton.IsEnabled = finished > 0;

            if (items.Count == 0)
            {
                SummaryText.Text = "No transfers yet";
                return;
            }

            var parts = new List<string>();
            if (running > 0)
            {
                parts.Add(running == 1 ? "1 transferring" : $"{running} transferring");
            }
            if (waiting > 0)
            {
                parts.Add(waiting == 1 ? "1 waiting" : $"{waiting} waiting");
            }
            if (finished > 0)
            {
                parts.Add(finished == 1 ? "1 finished" : $"{finished} finished");
            }
            SummaryText.Text = string.Join(" \u00b7 ", parts);
        }

        private void OnClearFinishedClick(object sender, RoutedEventArgs e)
        {
            _service?.ClearFinished();
        }

        private void OnCancelClick(object sender, RoutedEventArgs e)
        {
            if (sender is FrameworkElement { DataContext: TransferItem item })
            {
                _service?.Cancel(item);
            }
        }

        private void OnRetryClick(object sender, RoutedEventArgs e)
        {
            if (sender is FrameworkElement { DataContext: TransferItem item } &&
                _service?.Retry(item) == true)
            {
                AppEventLog.Current.LogOperationRetried(RetryOperation.Transfer, RetryReason.UserRequested);
            }
        }

        private void Post(Action action)
        {
            if (DispatcherQueue.HasThreadAccess)
            {
                action();
            }
            else
            {
                DispatcherQueue.TryEnqueue(() => action());
            }
        }
    }
}

namespace OpsDeskDrive.Services
{
    public sealed partial class DriveVaultService
    {
        public Task<UploadSummaryViewModel> UploadFileWithProgressAsync(
            string localPath,
            string fileName,
            string mimeType,
            string? parentId,
            bool resume,
            Action<ulong, ulong> onProgress,
            CancellationToken cancellationToken)
        {
            var client = RequireClient();
            return Task.Run(
                () =>
                {
                    cancellationToken.ThrowIfCancellationRequested();
                    var watch = new TransferProgressWatch(onProgress, cancellationToken);
                    try
                    {
                        UploadResult Send(bool resume) => client.UploadFileWithProgress(
                            localPath,
                            fileName,
                            mimeType,
                            parentId,
                            resume,
                            watch);
                        UploadResult res;
                        try
                        {
                            res = Send(resume);
                        }
                        catch (DriveException.InvalidArgument) when (resume)
                        {
                            // The same contents are somewhere else in the drive. The person chose this place,
                            // so they are stored once more.
                            res = Send(false);
                        }
                        return new UploadSummaryViewModel(
                            res.NodeId,
                            res.Version,
                            res.ChunkCount,
                            res.ResumedSkippedChunks,
                            res.SizeBytes,
                            res.Blake3Hash,
                            res.Replaced);
                    }
                    catch (DriveException.Cancelled)
                    {
                        throw new OperationCanceledException(cancellationToken);
                    }
                },
                cancellationToken);
        }

        public Task DownloadFileWithProgressAsync(
            string nodeId,
            string destinationPath,
            Action<ulong, ulong> onProgress,
            CancellationToken cancellationToken)
        {
            var client = RequireClient();
            return Task.Run(
                () =>
                {
                    cancellationToken.ThrowIfCancellationRequested();
                    var watch = new TransferProgressWatch(onProgress, cancellationToken);
                    try
                    {
                        client.DownloadFileWithProgress(nodeId, destinationPath, watch);
                    }
                    catch (DriveException.Cancelled)
                    {
                        throw new OperationCanceledException(cancellationToken);
                    }
                },
                cancellationToken);
        }
    }

    internal sealed class TransferProgressWatch : TransferProgress
    {
        private readonly Action<ulong, ulong> _onProgress;
        private readonly CancellationToken _cancellationToken;

        public TransferProgressWatch(Action<ulong, ulong> onProgress, CancellationToken cancellationToken)
        {
            _onProgress = onProgress;
            _cancellationToken = cancellationToken;
        }

        public bool OnProgress(ulong doneBytes, ulong totalBytes)
        {
            if (_cancellationToken.IsCancellationRequested)
            {
                return false;
            }
            _onProgress(doneBytes, totalBytes);
            return !_cancellationToken.IsCancellationRequested;
        }
    }
}
