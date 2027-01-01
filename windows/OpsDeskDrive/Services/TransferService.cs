using System.Collections.ObjectModel;
using System.ComponentModel;

namespace OpsDeskDrive.Services;

public enum TransferDirection
{
    Upload,
    Download,
}

public enum TransferState
{
    Queued,
    Running,
    Completed,
    Failed,
    Canceled,
}

/// <param name="Drive">The shared folder it goes into, or null for the own drive.</param>
public sealed record TransferUploadRequest(
    string LocalPath,
    string FileName,
    string MimeType,
    string? ParentId,
    bool Resume,
    object? Drive = null);

public sealed record TransferDownloadRequest(
    string NodeId,
    string FileName,
    string DestinationPath);

/// <returns>Whether there was a file of this name, which is an earlier version now.</returns>
public delegate Task<bool> UploadTransferOperation(
    TransferUploadRequest request,
    Action<ulong, ulong> reportProgress,
    CancellationToken cancellationToken);

public delegate Task DownloadTransferOperation(
    TransferDownloadRequest request,
    Action<ulong, ulong> reportProgress,
    CancellationToken cancellationToken);

/// <summary>One row in the transfers panel. All changes are published on the UI thread.</summary>
public sealed class TransferItem : INotifyPropertyChanged
{
    private readonly TransferUploadRequest? _upload;
    private readonly TransferDownloadRequest? _download;

    internal TransferItem(
        string title,
        TransferDirection direction,
        TransferUploadRequest? upload,
        TransferDownloadRequest? download,
        TransferState state = TransferState.Queued,
        string? error = null)
    {
        Title = title;
        Direction = direction;
        _upload = upload;
        _download = download;
        State = state;
        ErrorMessage = error ?? string.Empty;
    }

    public string Title { get; }

    public TransferDirection Direction { get; }

    public TransferState State { get; private set; }

    public ulong DoneBytes { get; private set; }

    public ulong TotalBytes { get; private set; }

    public bool CancelRequested { get; private set; }

    public string ErrorMessage { get; private set; }

    /// <summary>There was a file of this name, which is an earlier version now.</summary>
    public bool Replaced { get; internal set; }

    internal TransferUploadRequest? Upload => _upload;

    internal TransferDownloadRequest? Download => _download;

    internal CancellationTokenSource? Cancellation { get; set; }

    public double Progress => State == TransferState.Completed
        ? 100.0
        : TotalBytes == 0
            ? 0.0
            : Math.Clamp(DoneBytes * 100.0 / TotalBytes, 0.0, 100.0);

    public string DetailText
    {
        get
        {
            var bytes = TotalBytes > 0
                ? $"{PresentationFormat.FormatBytes(Math.Min(DoneBytes, TotalBytes))} of {PresentationFormat.FormatBytes(TotalBytes)}"
                : string.Empty;
            return State switch
            {
                TransferState.Queued => bytes.Length > 0 ? $"Waiting - {bytes}" : "Waiting",
                TransferState.Running when CancelRequested => "Canceling...",
                TransferState.Running when Direction == TransferDirection.Upload =>
                    bytes.Length > 0 ? $"Uploading - {bytes}" : "Uploading",
                TransferState.Running =>
                    bytes.Length > 0 ? $"Downloading - {bytes}" : "Downloading",
                TransferState.Completed when Replaced =>
                    "Uploaded. It replaced the file of that name, which is in its version history",
                TransferState.Completed => Direction == TransferDirection.Upload ? "Uploaded" : "Downloaded",
                TransferState.Canceled => "Canceled",
                TransferState.Failed => ErrorMessage.Length > 0 ? ErrorMessage : "Could not finish",
                _ => string.Empty,
            };
        }
    }

    public bool CanCancel =>
        (State is TransferState.Queued or TransferState.Running) && !CancelRequested;

    public bool CanRetry =>
        (_upload is not null || _download is not null) &&
        (State is TransferState.Failed or TransferState.Canceled);

    public bool IsFinished =>
        State is TransferState.Completed or TransferState.Failed or TransferState.Canceled;

    public event PropertyChangedEventHandler? PropertyChanged;

    internal void MarkQueued()
    {
        State = TransferState.Queued;
        DoneBytes = 0;
        TotalBytes = 0;
        CancelRequested = false;
        ErrorMessage = string.Empty;
        NotifyAll();
    }

    internal void MarkRunning()
    {
        State = TransferState.Running;
        CancelRequested = false;
        ErrorMessage = string.Empty;
        NotifyAll();
    }

    internal void MarkProgress(ulong doneBytes, ulong totalBytes)
    {
        if (DoneBytes == doneBytes && TotalBytes == totalBytes)
        {
            return;
        }
        DoneBytes = doneBytes;
        TotalBytes = totalBytes;
        Notify(nameof(DoneBytes), nameof(TotalBytes), nameof(Progress), nameof(DetailText));
    }

    internal void MarkCancelRequested()
    {
        if (CancelRequested)
        {
            return;
        }
        CancelRequested = true;
        Notify(nameof(CancelRequested), nameof(CanCancel), nameof(DetailText));
    }

    internal void MarkFinished(TransferState state, string? error)
    {
        State = state;
        ErrorMessage = error ?? string.Empty;
        CancelRequested = false;
        if (state == TransferState.Completed && TotalBytes > 0)
        {
            DoneBytes = TotalBytes;
        }
        NotifyAll();
    }

    private void NotifyAll()
    {
        Notify(
            nameof(State),
            nameof(DoneBytes),
            nameof(TotalBytes),
            nameof(CancelRequested),
            nameof(ErrorMessage),
            nameof(Progress),
            nameof(DetailText),
            nameof(CanCancel),
            nameof(CanRetry),
            nameof(IsFinished));
    }

    private void Notify(params string[] names)
    {
        foreach (var name in names)
        {
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
        }
    }
}

/// <summary>
/// Keeps at most four transfers running and queues the rest. Long work happens on worker
/// threads; the panel receives every change through the supplied post callback.
/// </summary>
public sealed class TransferService
{
    private const int MaxConcurrent = 4;

    private readonly object _gate = new();
    private readonly ObservableCollection<TransferItem> _items = new();
    private readonly List<TransferItem> _pending = new();
    private readonly Action<Action> _post;
    private readonly UploadTransferOperation _upload;
    private readonly DownloadTransferOperation _download;
    private readonly Func<Exception, string> _formatError;
    private readonly Func<Exception, bool> _isUnauthorized;
    private readonly Action? _sessionEnded;
    private readonly Action<TransferDirection, Exception>? _onError;
    private int _running;
    private bool _stopping;
    private bool _pendingClear;
    private bool _sessionEndedSignaled;
    private TaskCompletionSource _idle = CompletedSignal();
    private Task? _activeStop;

    public TransferService(
        Action<Action> post,
        UploadTransferOperation upload,
        DownloadTransferOperation download,
        Func<Exception, string> formatError,
        Func<Exception, bool> isUnauthorized,
        Action? sessionEnded = null,
        Action<TransferDirection, Exception>? onError = null)
    {
        _post = post;
        _upload = upload;
        _download = download;
        _formatError = formatError;
        _isUnauthorized = isUnauthorized;
        _sessionEnded = sessionEnded;
        _onError = onError;
        Items = new ReadOnlyObservableCollection<TransferItem>(_items);
    }

    public ReadOnlyObservableCollection<TransferItem> Items { get; }

    public bool HasActiveTransfers
    {
        get
        {
            lock (_gate)
            {
                return _running > 0 || _pending.Count > 0;
            }
        }
    }

    public event Action? Changed;

    public event Action<TransferItem>? TransferFinished;

    public TransferItem EnqueueUpload(TransferUploadRequest request)
    {
        var item = new TransferItem(request.FileName, TransferDirection.Upload, request, null);
        Enqueue(item);
        return item;
    }

    public TransferItem EnqueueDownload(TransferDownloadRequest request)
    {
        var item = new TransferItem(request.FileName, TransferDirection.Download, null, request);
        Enqueue(item);
        return item;
    }

    /// <summary>Shows a problem that happened before a file could be queued, such as a folder read error.</summary>
    public TransferItem ReportProblem(string title, TransferDirection direction, string message)
    {
        var item = new TransferItem(
            title,
            direction,
            null,
            null,
            TransferState.Failed,
            message);
        lock (_gate)
        {
            if (!_stopping)
            {
                _items.Add(item);
            }
        }
        Changed?.Invoke();
        return item;
    }

    public void Cancel(TransferItem item)
    {
        CancellationTokenSource? toCancel = null;
        lock (_gate)
        {
            if (item.State == TransferState.Queued)
            {
                _pending.Remove(item);
                item.MarkFinished(TransferState.Canceled, null);
            }
            else if (item.State == TransferState.Running)
            {
                item.MarkCancelRequested();
                toCancel = item.Cancellation;
            }
            else
            {
                return;
            }
        }

        if (toCancel is not null)
        {
            try
            {
                toCancel.Cancel();
            }
            catch (ObjectDisposedException)
            {
                // The transfer finished just before the cancel took effect.
            }
        }
        Changed?.Invoke();
    }

    public bool Retry(TransferItem item)
    {
        lock (_gate)
        {
            if (_stopping ||
                (item.Upload is null && item.Download is null) ||
                item.State is not (TransferState.Failed or TransferState.Canceled))
            {
                return false;
            }
            item.MarkQueued();
            if (!_pending.Contains(item))
            {
                _pending.Add(item);
            }
        }
        Pump();
        Changed?.Invoke();
        return true;
    }

    public void ClearFinished()
    {
        lock (_gate)
        {
            for (var index = _items.Count - 1; index >= 0; index--)
            {
                if (_items[index].IsFinished)
                {
                    _items.RemoveAt(index);
                }
            }
        }
        Changed?.Invoke();
    }

    public Task StopAllAsync(bool clear = true)
    {
        lock (_gate)
        {
            _pendingClear |= clear;
            if (_activeStop is { IsCompleted: false })
            {
                return _activeStop;
            }
            _activeStop = StopAllCoreAsync();
            return _activeStop;
        }
    }

    private void Enqueue(TransferItem item)
    {
        var accepted = false;
        lock (_gate)
        {
            if (!_stopping)
            {
                _items.Add(item);
                _pending.Add(item);
                accepted = true;
            }
            else
            {
                item.MarkFinished(TransferState.Canceled, null);
            }
        }
        if (accepted)
        {
            Pump();
            Changed?.Invoke();
        }
    }

    private void Pump()
    {
        var changed = false;
        lock (_gate)
        {
            if (_stopping)
            {
                return;
            }
            while (_running < MaxConcurrent && _pending.Count > 0)
            {
                var item = _pending[0];
                _pending.RemoveAt(0);
                if (item.State != TransferState.Queued)
                {
                    continue;
                }

                item.Cancellation = new CancellationTokenSource();
                item.MarkRunning();
                _running++;
                changed = true;
                var token = item.Cancellation.Token;
                _ = Task.Run(() => RunAsync(item, token));
            }
        }
        if (changed)
        {
            Changed?.Invoke();
        }
    }

    private async Task RunAsync(TransferItem item, CancellationToken cancellationToken)
    {
        try
        {
            void Report(ulong doneBytes, ulong totalBytes)
            {
                _post(() =>
                {
                    if (item.State != TransferState.Running || item.CancelRequested)
                    {
                        return;
                    }
                    item.MarkProgress(doneBytes, totalBytes);
                    Changed?.Invoke();
                });
            }

            if (item.Upload is { } upload)
            {
                item.Replaced = await _upload(upload, Report, cancellationToken).ConfigureAwait(false);
            }
            else if (item.Download is { } download)
            {
                await _download(download, Report, cancellationToken).ConfigureAwait(false);
            }

            _post(() => Finish(item, TransferState.Completed, null));
        }
        catch (OperationCanceledException)
        {
            _post(() => Finish(item, TransferState.Canceled, null));
        }
        catch (Exception) when (cancellationToken.IsCancellationRequested)
        {
            _post(() => Finish(item, TransferState.Canceled, null));
        }
        catch (Exception ex) when (_isUnauthorized(ex))
        {
            _onError?.Invoke(item.Direction, ex);
            var message = _formatError(ex);
            _post(() =>
            {
                Finish(item, TransferState.Failed, message);
                SignalSessionEnded();
            });
        }
        catch (Exception ex)
        {
            _onError?.Invoke(item.Direction, ex);
            var message = _formatError(ex);
            _post(() => Finish(item, TransferState.Failed, message));
        }
    }

    private void Finish(TransferItem item, TransferState state, string? error)
    {
        lock (_gate)
        {
            var wasRunning = item.State == TransferState.Running;
            item.MarkFinished(state, error);
            item.Cancellation?.Dispose();
            item.Cancellation = null;
            if (wasRunning && _running > 0)
            {
                _running--;
            }
            if (_running == 0)
            {
                _idle.TrySetResult();
            }
        }
        Changed?.Invoke();
        TransferFinished?.Invoke(item);
        Pump();
    }

    private void SignalSessionEnded()
    {
        if (_sessionEndedSignaled)
        {
            return;
        }
        _sessionEndedSignaled = true;
        _ = StopAllAsync(clear: false);
        _sessionEnded?.Invoke();
    }

    private async Task StopAllCoreAsync()
    {
        Task idle;
        List<CancellationTokenSource> toCancel = new();
        lock (_gate)
        {
            _stopping = true;
            _pending.Clear();
            foreach (var item in _items)
            {
                if (item.State == TransferState.Queued)
                {
                    item.MarkFinished(TransferState.Canceled, null);
                }
                else if (item.State == TransferState.Running)
                {
                    item.MarkCancelRequested();
                    if (item.Cancellation is not null)
                    {
                        toCancel.Add(item.Cancellation);
                    }
                }
            }
            if (_pendingClear)
            {
                _items.Clear();
            }
            _idle = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            if (_running == 0)
            {
                _idle.TrySetResult();
            }
            idle = _idle.Task;
        }

        foreach (var cancellation in toCancel)
        {
            try
            {
                cancellation.Cancel();
            }
            catch (ObjectDisposedException)
            {
                // The transfer finished while stopping.
            }
        }
        Changed?.Invoke();

        // A transfer notices the request at its next piece. A dead connection must not hold up signing out.
        using (var stopWaiting = new CancellationTokenSource())
        {
            await Task.WhenAny(idle, Task.Delay(TimeSpan.FromSeconds(10), stopWaiting.Token));
            stopWaiting.Cancel();
        }

        lock (_gate)
        {
            if (_pendingClear)
            {
                _items.Clear();
            }
            _stopping = false;
            _pendingClear = false;
            _activeStop = null;
            _sessionEndedSignaled = false;
        }
        Changed?.Invoke();
        Pump();
    }

    private static TaskCompletionSource CompletedSignal()
    {
        var source = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        source.SetResult();
        return source;
    }
}
