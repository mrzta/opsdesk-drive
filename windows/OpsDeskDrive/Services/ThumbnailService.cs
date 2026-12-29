using System.Security.Cryptography;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using OpsDeskDrive.Models;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;

namespace OpsDeskDrive.Services;

/// <summary>
/// Makes small image thumbnails in memory from decrypted previews. Nothing is written to disk,
/// only a few files are decrypted at once, and the cancel source clears everything on a folder change.
/// </summary>
public sealed class ThumbnailService : IDisposable
{
    private const int MaxParallel = 3;
    private const int MaxCached = 64;
    private const uint MaxThumbnailPixels = 320;
    private const ulong MaxSourcePixels = 48_000_000UL;

    private readonly DriveVaultService _vault;
    private readonly SemaphoreSlim _limit = new(MaxParallel, MaxParallel);
    private readonly object _gate = new();
    private readonly Dictionary<string, ImageSource> _cache = new(StringComparer.Ordinal);
    private readonly Queue<string> _cacheOrder = new();
    private CancellationTokenSource _epoch = new();
    private bool _disposed;

    public ThumbnailService(DriveVaultService vault)
    {
        _vault = vault;
    }

    public bool TryGetCached(string nodeId, out ImageSource? image)
    {
        lock (_gate)
        {
            if (!_disposed && _cache.TryGetValue(nodeId, out var cached))
            {
                image = cached;
                return true;
            }
        }
        image = null;
        return false;
    }

    public void Remove(string nodeId)
    {
        lock (_gate)
        {
            if (_cache.Remove(nodeId))
            {
                var others = _cacheOrder.Where(id => id != nodeId).ToArray();
                _cacheOrder.Clear();
                foreach (var id in others)
                {
                    _cacheOrder.Enqueue(id);
                }
            }
        }
    }

    /// <summary>Forget cached pictures and stop work from the previous folder.</summary>
    public void Reset()
    {
        CancellationTokenSource previous;
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }
            previous = _epoch;
            _epoch = new CancellationTokenSource();
            _cache.Clear();
            _cacheOrder.Clear();
        }
        // Old requests hold linked tokens from this source and finish on their own.
        previous.Cancel();
    }

    public async Task<ImageSource?> LoadAsync(DriveItemViewModel item, CancellationToken cancel)
    {
        if (!ThumbnailRules.CanThumbnail(item.IsDir, item.Name, item.MimeType, item.SizeBytes))
        {
            return null;
        }
        if (TryGetCached(item.NodeId, out var cached) && cached is not null)
        {
            return cached;
        }

        CancellationToken epochToken;
        lock (_gate)
        {
            if (_disposed)
            {
                throw new ObjectDisposedException(nameof(ThumbnailService));
            }
            epochToken = _epoch.Token;
        }

        using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancel, epochToken);
        await _limit.WaitAsync(linked.Token);
        try
        {
            linked.Token.ThrowIfCancellationRequested();
            if (TryGetCached(item.NodeId, out cached) && cached is not null)
            {
                return cached;
            }

            // The small picture that a device stored saves fetching the whole file.
            var small = await _vault.PhotoPreviewsAsync([item.NodeId]);
            if (small.TryGetValue(item.NodeId, out var stored))
            {
                var ready = await DecodeAsync(stored, linked.Token);
                Store(item.NodeId, ready);
                return ready;
            }
            var preview = await _vault.PreviewFileAsync(item.NodeId);
            var data = preview.Data;
            try
            {
                linked.Token.ThrowIfCancellationRequested();
                if (preview.SizeBytes > ThumbnailRules.MaxBytes)
                {
                    return null;
                }

                var image = await DecodeAsync(data, linked.Token);
                linked.Token.ThrowIfCancellationRequested();
                Store(item.NodeId, image);
                return image;
            }
            finally
            {
                CryptographicOperations.ZeroMemory(data);
            }
        }
        finally
        {
            _limit.Release();
        }
    }

    private void Store(string nodeId, ImageSource image)
    {
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }
            if (_cache.ContainsKey(nodeId))
            {
                _cache[nodeId] = image;
                return;
            }
            _cache[nodeId] = image;
            _cacheOrder.Enqueue(nodeId);
            while (_cache.Count > MaxCached && _cacheOrder.Count > 0)
            {
                _cache.Remove(_cacheOrder.Dequeue());
            }
        }
    }

    private static async Task<ImageSource> DecodeAsync(byte[] data, CancellationToken cancel)
    {
        using var stream = new InMemoryRandomAccessStream();
        using (var writer = new DataWriter(stream.GetOutputStreamAt(0)))
        {
            writer.WriteBytes(data);
            await writer.StoreAsync();
            await writer.FlushAsync();
            writer.DetachStream();
        }

        cancel.ThrowIfCancellationRequested();
        stream.Seek(0);
        var decoder = await BitmapDecoder.CreateAsync(stream);
        cancel.ThrowIfCancellationRequested();
        if (decoder.PixelWidth == 0 || decoder.PixelHeight == 0 ||
            decoder.PixelWidth > 16000 || decoder.PixelHeight > 16000 ||
            (ulong)decoder.PixelWidth * decoder.PixelHeight > MaxSourcePixels)
        {
            throw new InvalidOperationException("This picture is too large to show as a thumbnail.");
        }

        stream.Seek(0);
        var bitmap = new BitmapImage();
        if (decoder.PixelWidth >= decoder.PixelHeight)
        {
            bitmap.DecodePixelWidth = Math.Min((int)decoder.PixelWidth, (int)MaxThumbnailPixels);
        }
        else
        {
            bitmap.DecodePixelHeight = Math.Min((int)decoder.PixelHeight, (int)MaxThumbnailPixels);
        }
        await bitmap.SetSourceAsync(stream);
        cancel.ThrowIfCancellationRequested();
        return bitmap;
    }

    public void Dispose()
    {
        CancellationTokenSource current;
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }
            _disposed = true;
            current = _epoch;
            _cache.Clear();
            _cacheOrder.Clear();
        }
        current.Cancel();
    }
}
