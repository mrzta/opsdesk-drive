using System.Security.Cryptography;
using OpsDesk.Drive.Ffi;
using Windows.System.Power;

namespace OpsDeskDrive.Services;

/// <summary>How photo search is doing, in words for the person.</summary>
public sealed record PhotoSearchStatus(string Text, double? Percent = null, bool IsProblem = false);

/// <summary>
/// Finds photos by what they show. This PC looks at the photos itself while the app is open and the PC is
/// plugged in. What it finds is sealed and shared with the owner's other devices. Neither the photos nor
/// the words of a search are seen by the server.
/// </summary>
public sealed class PhotoSearchService : IDisposable
{
    private const uint MostHits = 200;
    private const uint AtOnce = 32;
    private static readonly TimeSpan BetweenLooks = TimeSpan.FromMinutes(5);
    private static readonly TimeSpan BetweenTidying = TimeSpan.FromHours(12);
    private static readonly TimeSpan KeepModelFor = TimeSpan.FromMinutes(5);

    private readonly DriveVaultService _vault;
    private readonly PhotoModel _model;
    private readonly string _packs = Path.Combine(AppSettingsService.AppDataDir, "photo-search");
    private readonly string _modelFolder = Path.Combine(AppSettingsService.AppDataDir, "photo-model");
    private readonly Lock _gate = new();
    private readonly Timer _rest;
    private CancellationTokenSource? _running;
    private PhotoSearch? _search;

    public PhotoSearchService(DriveVaultService vault)
    {
        _vault = vault;
        _model = new PhotoModel(_modelFolder);
        _rest = new Timer(_ => _model.Rest());
    }

    /// <summary>Raised on a background thread.</summary>
    public event Action<PhotoSearchStatus>? StatusChanged;

    public PhotoSearchStatus Status { get; private set; } = new("Off");

    public bool IsOn
    {
        get
        {
            lock (_gate)
            {
                return _running is not null;
            }
        }
    }

    /// <summary>For whoever is signed in now. Goes on until <see cref="Stop"/>.</summary>
    public void Start()
    {
        Stop();
        var running = new CancellationTokenSource();
        lock (_gate)
        {
            _running = running;
        }
        _ = Task.Run(() => WorkAsync(running.Token));
    }

    public void Stop()
    {
        CancellationTokenSource? running;
        lock (_gate)
        {
            (running, _running, _search) = (_running, null, null);
        }
        running?.Cancel();
        _model.Rest();
        Tell(new PhotoSearchStatus("Off"));
    }

    /// <summary>Also gives back the room that the model takes. What was found stays, for the next time.</summary>
    public void TurnOff()
    {
        Stop();
        Remove(_modelFolder);
    }

    /// <summary>Remove what this PC keeps for the account that signs out.</summary>
    public void ForgetHere()
    {
        TurnOff();
        Remove(_packs);
    }

    private static void Remove(string folder)
    {
        try
        {
            Directory.Delete(folder, recursive: true);
        }
        catch (IOException)
        {
            // It was not there, or a last step of the work still has a file open. What stays is sealed.
        }
    }

    /// <summary>Turn it off and remove what was found, from the server and so from all devices.</summary>
    public Task EraseAsync()
    {
        Stop();
        return Task.Run(() =>
        {
            using var search = Open();
            search.Erase();
            Remove(_modelFolder);
        });
    }

    /// <summary>The photos that show what the words say, best first. Empty while it is not ready.</summary>
    public Task<IReadOnlyList<string>> SearchAsync(string words) => Task.Run<IReadOnlyList<string>>(() =>
    {
        PhotoSearch? search;
        lock (_gate)
        {
            search = _search;
        }
        if (search is null || string.IsNullOrWhiteSpace(words))
        {
            return [];
        }
        var list = _model.Understand(words);
        _rest.Change(KeepModelFor, Timeout.InfiniteTimeSpan);
        return search.Search(list, DriveFfiMethods.PhotoModel().LowestScore, MostHits).Select(hit => hit.NodeId).ToList();
    });

    private PhotoSearch Open()
    {
        var model = DriveFfiMethods.PhotoModel();
        return _vault.OpenPhotoSearch(_packs, model.Model, model.Dimensions);
    }

    private async Task WorkAsync(CancellationToken stop)
    {
        var tidied = DateTimeOffset.MinValue;
        while (!stop.IsCancellationRequested)
        {
            try
            {
                if (!_model.IsThere)
                {
                    await Task.Run(() => _vault.FetchPhotoModel(_modelFolder, new Download(this, stop)), stop);
                }
                PhotoSearch search;
                lock (_gate)
                {
                    stop.ThrowIfCancellationRequested();
                    search = _search ??= Open();
                }
                search.Refresh();
                await LookAsync(search, stop);
                if (DateTimeOffset.UtcNow - tidied > BetweenTidying)
                {
                    search.Tidy();
                    tidied = DateTimeOffset.UtcNow;
                }
                await Task.Delay(BetweenLooks, stop);
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (DriveException.Cancelled)
            {
                return;
            }
            catch (Exception ex)
            {
                if (stop.IsCancellationRequested)
                {
                    return;
                }
                Tell(new PhotoSearchStatus(Problem(ex), IsProblem: true));
                AppEventLog.Current.LogActionFailed(AppAction.Other, ex);
                try
                {
                    await Task.Delay(BetweenLooks, stop);
                }
                catch (OperationCanceledException)
                {
                    return;
                }
            }
        }
    }

    private async Task LookAsync(PhotoSearch search, CancellationToken stop)
    {
        while (true)
        {
            var progress = search.Progress(videos: false);
            var next = search.NextPhotos(AtOnce, videos: false);
            if (next.Length == 0)
            {
                Tell(new PhotoSearchStatus(progress.Seen == 1
                    ? "1 photo can be found by what it shows."
                    : $"{progress.Seen:N0} photos can be found by what they show."));
                return;
            }
            var done = progress.Seen;
            foreach (var photo in next)
            {
                await WaitForPowerAsync(stop);
                stop.ThrowIfCancellationRequested();
                Tell(new PhotoSearchStatus(
                    $"Looking at your photos on this PC: {done:N0} of {progress.Seen + progress.Left:N0}",
                    100.0 * done / Math.Max(1, progress.Seen + progress.Left)));
                await LookAtAsync(search, photo);
                done++;
            }
            search.Store();
        }
    }

    private async Task LookAtAsync(PhotoSearch search, PhotoToSee photo)
    {
        byte[] file;
        try
        {
            file = (await _vault.PreviewFileAsync(photo.NodeId)).Data;
        }
        catch (DriveException.InvalidArgument)
        {
            // Too large to open in memory.
            search.Skip(photo.Content);
            return;
        }
        catch (DriveException.NotFound)
        {
            // Deleted just now. The next listing no longer has it.
            search.Skip(photo.Content);
            return;
        }
        try
        {
            var opened = await PhotoModel.OpenAsync(file);
            search.Add(photo.Content, null, opened.Place, _model.Look(opened.Numbers));
        }
        catch (InvalidOperationException)
        {
            // Such as HEIC without its Windows extension. A phone can still do it.
            search.Skip(photo.Content);
        }
        finally
        {
            CryptographicOperations.ZeroMemory(file);
        }
    }

    private async Task WaitForPowerAsync(CancellationToken stop)
    {
        while (PowerManager.PowerSupplyStatus == PowerSupplyStatus.NotPresent)
        {
            Tell(new PhotoSearchStatus("Goes on when this PC is plugged in."));
            await Task.Delay(TimeSpan.FromSeconds(20), stop);
        }
    }

    private static string Problem(Exception ex) => ex switch
    {
        DriveException.NotFound => "Your server does not have photo search yet. Update the server first.",
        DriveException.OlderCopy => "Waits until you decide about the older copy on the server.",
        _ => ErrorText.FormatError(ex),
    };

    private void Tell(PhotoSearchStatus status)
    {
        Status = status;
        StatusChanged?.Invoke(status);
    }

    public void Dispose()
    {
        Stop();
        _rest.Dispose();
        _model.Dispose();
    }

    private sealed class Download(PhotoSearchService owner, CancellationToken stop) : TransferProgress
    {
        private ulong _shown = ulong.MaxValue;

        public bool OnProgress(ulong doneBytes, ulong totalBytes)
        {
            var percent = doneBytes * 100 / Math.Max(1, totalBytes);
            if (percent != _shown && !stop.IsCancellationRequested)
            {
                _shown = percent;
                owner.Tell(new PhotoSearchStatus(
                    $"Getting what photo search needs from your server: {percent}% of {totalBytes / 1_000_000:N0} MB",
                    percent));
            }
            return !stop.IsCancellationRequested;
        }
    }
}
