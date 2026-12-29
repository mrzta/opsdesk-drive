using System.Security.Cryptography;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using OpsDesk.Drive.Ffi;
using Windows.Graphics.Imaging;
using Windows.Networking.Connectivity;
using Windows.Storage;
using Windows.Storage.FileProperties;
using Windows.Storage.Streams;
using FileAttributes = System.IO.FileAttributes;

namespace OpsDeskDrive.Services;

/// <summary>
/// Small pictures for the Photos page. They come from this PC or from the drive, many in one request. What
/// nobody has made yet is made here and stored sealed, so that no other device has to fetch the whole file
/// for it. Belongs to the UI thread.
/// </summary>
internal sealed class PhotoPreviews
{
    private const int InMemory = 500;
    private const int AtOnce = 60;
    private const int RequestsAtOnce = 2;
    private const uint Side = 480;
    private const int LargestPreview = 60_000;
    private const ulong LargestPhoto = 50UL * 1024 * 1024;
    /// <summary>What a small picture may cost where the connection is paid for by the amount.</summary>
    private const ulong SmallPhoto = 1024 * 1024;
    private const FileAttributes NotHere = FileAttributes.Offline | (FileAttributes)0x0040_0000 | (FileAttributes)0x0004_0000;

    private sealed record Wish(NodeSummary Photo, Func<bool> Wanted, TaskCompletionSource<ImageSource?> Answer);

    private readonly DriveVaultService _vault;
    private readonly Func<string?> _folder;
    private readonly DispatcherQueueTimer _soon;
    private readonly Dictionary<string, LinkedListNode<(string Key, BitmapImage Picture)>> _recent = new(StringComparer.Ordinal);
    private readonly LinkedList<(string Key, BitmapImage Picture)> _order = new();
    private readonly List<Wish> _wishes = [];
    private readonly HashSet<string> _impossible = new(StringComparer.Ordinal);
    private readonly SemaphoreSlim _making = new(2, 2);
    private int _requests;
    private int _account;

    /// <summary><paramref name="folder"/> is where File Explorer shows the drive, if it does.</summary>
    public PhotoPreviews(DriveVaultService vault, Func<string?> folder)
    {
        _vault = vault;
        _folder = folder;
        _soon = DispatcherQueue.GetForCurrentThread().CreateTimer();
        _soon.Interval = TimeSpan.FromMilliseconds(15);
        _soon.IsRepeating = false;
        _soon.Tick += (_, _) => _ = AskAsync();
    }

    /// <summary>Whether what is fetched may cost money.</summary>
    internal static bool IsMetered =>
        NetworkInformation.GetInternetConnectionProfile()?.GetConnectionCost().NetworkCostType is
            NetworkCostType.Fixed or NetworkCostType.Variable;

    private static string Folder => Path.Combine(AppSettingsService.AppDataDir, "PhotoPreviews");

    /// <summary>
    /// Which photos say nothing about when they were taken, so that nobody looks twice. Not in a way that
    /// tells anybody what is in the drive.
    /// </summary>
    private static string WithoutDate => Path.Combine(Folder, "without-date.txt");

    public static IReadOnlyCollection<string> ReadWithoutDate()
    {
        try
        {
            return File.ReadAllLines(WithoutDate);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return [];
        }
    }

    /// <summary>Another one after it got other contents.</summary>
    public static string LookedInto(NodeSummary photo) =>
        Convert.ToHexString(SHA256.HashData(System.Text.Encoding.UTF8.GetBytes(photo.NodeId + photo.ContentId)))[..24];

    public static void AddWithoutDate(string photo)
    {
        try
        {
            Directory.CreateDirectory(Folder);
            File.AppendAllText(WithoutDate, photo + "\n");
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            // It is looked into again after the next start.
        }
    }

    /// <summary>The same after a photo is starred, renamed or put into an album.</summary>
    private static string Key(NodeSummary photo) =>
        photo.ContentId.Length > 0 ? photo.ContentId : $"{photo.NodeId}-{photo.Version}";

    /// <summary>After signing in, so that small pictures stay on this PC as well.</summary>
    public async Task KeepOnThisPcAsync()
    {
        try
        {
            await _vault.KeepPhotoPreviewsAsync(Folder);
        }
        catch (Exception ex) when (ex is DriveException or InvalidOperationException)
        {
            // They are fetched each time then.
        }
    }

    public void Forget()
    {
        _account++;
        _recent.Clear();
        _order.Clear();
        _impossible.Clear();
        _wishes.ForEach(wish => wish.Answer.TrySetResult(null));
        _wishes.Clear();
    }

    /// <summary>When somebody signs out. What was here is sealed, but of no use to anybody any more.</summary>
    public void ForgetHere()
    {
        Forget();
        try
        {
            Directory.Delete(Folder, recursive: true);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            // It was not there, or is tidied after the next time somebody signs in.
        }
    }

    /// <summary>For the made-up photos of the sample pages.</summary>
    public Func<NodeSummary, ImageSource>? Sample { get; set; }

    public ImageSource? Ready(NodeSummary photo)
    {
        if (Sample is not null)
        {
            return Sample(photo);
        }
        if (!_recent.TryGetValue(Key(photo), out var found))
        {
            return null;
        }
        _order.Remove(found);
        _order.AddFirst(found);
        return found.Value.Picture;
    }

    /// <summary>Nothing if there is none, or if it is no longer <paramref name="wanted"/> when its turn comes.</summary>
    public Task<ImageSource?> GetAsync(NodeSummary photo, Func<bool> wanted)
    {
        if (Ready(photo) is ImageSource ready)
        {
            return Task.FromResult<ImageSource?>(ready);
        }
        var wish = new Wish(photo, wanted, new TaskCompletionSource<ImageSource?>());
        _wishes.Add(wish);
        if (!_soon.IsRunning)
        {
            _soon.Start();
        }
        return wish.Answer.Task;
    }

    private async Task AskAsync()
    {
        while (_requests < RequestsAtOnce && _wishes.Count > 0)
        {
            foreach (var past in _wishes.Where(wish => !wish.Wanted()).ToList())
            {
                _wishes.Remove(past);
                past.Answer.TrySetResult(null);
            }
            // What came on screen last is what the person looks at now.
            var some = _wishes.Skip(Math.Max(0, _wishes.Count - AtOnce)).ToList();
            if (some.Count == 0)
            {
                return;
            }
            _wishes.RemoveRange(_wishes.Count - some.Count, some.Count);
            _requests++;
            try
            {
                await AnswerAsync(some);
            }
            finally
            {
                _requests--;
            }
        }
    }

    private async Task AnswerAsync(List<Wish> some)
    {
        var account = _account;
        Dictionary<string, byte[]> found;
        try
        {
            found = await _vault.PhotoPreviewsAsync(some.Select(wish => wish.Photo.NodeId).Distinct().ToArray());
        }
        catch (Exception ex) when (ex is DriveException or InvalidOperationException)
        {
            // Without a connection there is nothing to make them from either.
            some.ForEach(wish => wish.Answer.TrySetResult(null));
            return;
        }
        foreach (var wish in some)
        {
            BitmapImage? picture = null;
            if (!wish.Wanted())
            {
                // Scrolled away meanwhile. It is on this PC now, for the next time.
                wish.Answer.TrySetResult(null);
                continue;
            }
            if (account == _account && found.TryGetValue(wish.Photo.NodeId, out var bytes))
            {
                picture = await ShowAsync(wish.Photo, bytes);
            }
            if (picture is not null || account != _account)
            {
                wish.Answer.TrySetResult(picture);
            }
            else
            {
                _ = MakeAsync(wish, account);
            }
        }
    }

    private async Task<BitmapImage?> ShowAsync(NodeSummary photo, byte[] bytes)
    {
        try
        {
            using var stream = await StreamOfAsync(bytes);
            var picture = new BitmapImage();
            await picture.SetSourceAsync(stream);
            Remember(Key(photo), picture);
            return picture;
        }
        catch (Exception ex) when (IsUnreadable(ex))
        {
            return null;
        }
    }

    private void Remember(string key, BitmapImage picture)
    {
        if (_recent.Remove(key, out var before))
        {
            _order.Remove(before);
        }
        _recent[key] = _order.AddFirst((key, picture));
        while (_order.Last is { } oldest && _order.Count > InMemory)
        {
            _order.RemoveLast();
            _recent.Remove(oldest.Value.Key);
        }
    }

    private async Task MakeAsync(Wish wish, int account)
    {
        var photo = wish.Photo;
        await _making.WaitAsync();
        try
        {
            if (account != _account || !wish.Wanted() || _impossible.Contains(Key(photo)))
            {
                return;
            }
            if (Ready(photo) is ImageSource ready)
            {
                // Somebody else waited for the same one.
                wish.Answer.TrySetResult(ready);
                return;
            }
            var made = await FromThisPcAsync(photo, wish.Wanted);
            if (made is null && !wish.Wanted())
            {
                return;
            }
            if (made is null && photo.SizeBytes > SmallPhoto && IsMetered)
            {
                // Another time.
                return;
            }
            made ??= await FromTheDriveAsync(photo);
            if (account != _account)
            {
                return;
            }
            if (made is null)
            {
                _impossible.Add(Key(photo));
                return;
            }
            wish.Answer.TrySetResult(await ShowAsync(photo, made));
            await _vault.StorePhotoPreviewAsync(photo.NodeId, made);
        }
        catch (Exception ex) when (ex is DriveException.Network or DriveException.Server)
        {
            // Another time.
        }
        catch (Exception ex) when (ex is DriveException or InvalidOperationException || IsUnreadable(ex))
        {
            _impossible.Add(Key(photo));
        }
        finally
        {
            _making.Release();
            wish.Answer.TrySetResult(null);
        }
    }

    /// <summary>
    /// With what Windows can open, which includes videos. Only for files that are all here, as opening others
    /// would download them.
    /// </summary>
    private async Task<byte[]?> FromThisPcAsync(NodeSummary photo, Func<bool> wanted)
    {
        if (_folder() is not { Length: > 0 } folder || LocalPath.For(folder, photo.Path) is not string path)
        {
            return null;
        }
        try
        {
            var here = new FileInfo(path);
            if (!here.Exists || (here.Attributes & NotHere) != 0 || (ulong)here.Length != photo.SizeBytes)
            {
                return null;
            }
            if (photo.ContentId.Length == 0)
            {
                return null;
            }
            var file = await StorageFile.GetFileFromPathAsync(path);
            using var small = await file.GetThumbnailAsync(ThumbnailMode.SingleItem, Side, ThumbnailOptions.ResizeThumbnail);
            if (small is not { Type: ThumbnailType.Image, Size: > 0 } || await ShrinkAsync(small) is not byte[] made)
            {
                return null;
            }
            // The same name and size are not enough: others would be shown a picture of something else.
            return await Task.Run(() => HasContents(path, photo.ContentId, wanted)) ? made : null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or ArgumentException || IsUnreadable(ex))
        {
            return null;
        }
    }

    /// <summary>Not either if it is no longer <paramref name="wanted"/>. A long video takes a while to read.</summary>
    private static bool HasContents(string path, string contentId, Func<bool> wanted)
    {
        using var hash = new ContentHash();
        // Whoever works with the file is not kept from it.
        using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        var part = new byte[1024 * 1024];
        int read;
        while ((read = file.Read(part)) > 0)
        {
            if (!wanted())
            {
                return false;
            }
            hash.Add(read == part.Length ? part : part[..read]);
        }
        return hash.Hex().StartsWith(contentId, StringComparison.Ordinal);
    }

    private async Task<byte[]?> FromTheDriveAsync(NodeSummary photo)
    {
        if (PhotoTimeline.IsVideo(photo) || photo.SizeBytes > LargestPhoto)
        {
            return null;
        }
        var file = (await _vault.PreviewFileAsync(photo.NodeId)).Data;
        try
        {
            using var stream = await StreamOfAsync(file);
            return await ShrinkAsync(stream);
        }
        finally
        {
            CryptographicOperations.ZeroMemory(file);
        }
    }

    private static async Task<byte[]?> ShrinkAsync(IRandomAccessStream picture)
    {
        var decoder = await BitmapDecoder.CreateAsync(picture);
        // As it is stored. The turn that the camera noted comes after that.
        var by = Math.Min(1.0, (double)Side / Math.Max(1, Math.Max(decoder.PixelWidth, decoder.PixelHeight)));
        var size = new BitmapTransform
        {
            ScaledWidth = Math.Max(1, (uint)(decoder.PixelWidth * by)),
            ScaledHeight = Math.Max(1, (uint)(decoder.PixelHeight * by)),
            InterpolationMode = BitmapInterpolationMode.Fant,
        };
        using var small = await decoder.GetSoftwareBitmapAsync(
            BitmapPixelFormat.Bgra8, BitmapAlphaMode.Premultiplied, size,
            ExifOrientationMode.RespectExifOrientation, ColorManagementMode.ColorManageToSRgb);
        foreach (var quality in new[] { 0.8, 0.65, 0.45, 0.25 })
        {
            using var stream = new InMemoryRandomAccessStream();
            var encoder = await BitmapEncoder.CreateAsync(
                BitmapEncoder.JpegEncoderId, stream,
                new BitmapPropertySet { ["ImageQuality"] = new(quality, Windows.Foundation.PropertyType.Single) });
            encoder.SetSoftwareBitmap(small);
            await encoder.FlushAsync();
            if (stream.Size <= LargestPreview)
            {
                var bytes = new byte[stream.Size];
                await stream.AsStreamForRead().ReadExactlyAsync(bytes);
                return bytes;
            }
        }
        return null;
    }

    internal static async Task<InMemoryRandomAccessStream> StreamOfAsync(byte[] bytes)
    {
        var stream = new InMemoryRandomAccessStream();
        using (var writer = new DataWriter(stream.GetOutputStreamAt(0)))
        {
            writer.WriteBytes(bytes);
            await writer.StoreAsync();
            writer.DetachStream();
        }
        stream.Seek(0);
        return stream;
    }

    /// <summary>What Windows says of pictures that it has no codec for, or that are damaged.</summary>
    internal static bool IsUnreadable(Exception ex) =>
        ex is System.Runtime.InteropServices.COMException or ArgumentException or NotSupportedException or OutOfMemoryException;
}
