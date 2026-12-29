using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>What the Photos page asks the drive for.</summary>
public sealed partial class DriveVaultService
{
    /// <summary>A server far away takes its time for each change.</summary>
    private const int ChangesAtOnce = 6;

    internal Task<IReadOnlyList<NodeSummary>> ListPhotosAsync()
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<NodeSummary>>(() => client.ListNodes().Where(PhotoTimeline.Belongs).ToList());
    }

    /// <summary>Keep small pictures on this PC, as sealed as they are on the server.</summary>
    internal Task KeepPhotoPreviewsAsync(string folder)
    {
        var client = RequireClient();
        return Task.Run(() => client.KeepPreviewsIn(folder));
    }

    internal Task<Dictionary<string, byte[]>> PhotoPreviewsAsync(string[] nodeIds)
    {
        var client = RequireClient();
        return Task.Run(() => client.PhotoPreviews(nodeIds).ToDictionary(preview => preview.NodeId, preview => preview.Picture));
    }

    internal Task StorePhotoPreviewAsync(string nodeId, byte[] picture)
    {
        var client = RequireClient();
        return Task.Run(() => client.StorePhotoPreview(nodeId, picture));
    }

    internal Task<PhotoDetails> PhotoDetailsAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.PhotoDetails(nodeId));
    }

    /// <summary>To play a video while it is fetched and decrypted, so that none of it is on disk.</summary>
    internal Task<Stream> OpenStreamAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run<Stream>(() => new DriveFileStream(client.OpenFile(nodeId)));
    }

    /// <summary>Looks into a photo or video that has no date, and notes the one it says.</summary>
    internal Task<long?> FindPhotoDateAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.FindDate(nodeId));
    }

    internal Task SetPhotoDateAsync(string nodeId, long takenAt)
    {
        var client = RequireClient();
        return Task.Run(() => client.SetTakenAt(nodeId, takenAt));
    }

    internal Task ChangeAlbumsAsync(IEnumerable<string> nodeIds, string[] add, string[] remove)
    {
        var client = RequireClient();
        return ForEachAsync(nodeIds, id => client.ChangeAlbums(id, add, remove));
    }

    internal Task SetStarredAsync(IEnumerable<string> nodeIds, bool starred)
    {
        var client = RequireClient();
        return ForEachAsync(nodeIds, id => client.SetStarred(id, starred));
    }

    /// <summary>Move files, not folders, to the trash. Tells which ones moved, and the first problem.</summary>
    internal async Task<(IReadOnlyList<string> Moved, Exception? Problem)> TrashFilesAsync(IEnumerable<string> nodeIds)
    {
        var client = RequireClient();
        var moved = new System.Collections.Concurrent.ConcurrentBag<string>();
        try
        {
            await ForEachAsync(nodeIds, id =>
            {
                client.DeleteNode(id);
                moved.Add(id);
            });
            return (moved.ToArray(), null);
        }
        catch (Exception ex)
        {
            return (moved.ToArray(), ex);
        }
    }

    /// <summary>All are tried. Afterwards the first problem is thrown, if there was one.</summary>
    private static async Task ForEachAsync(IEnumerable<string> nodeIds, Action<string> work)
    {
        Exception? problem = null;
        await Parallel.ForEachAsync(
            nodeIds,
            new ParallelOptions { MaxDegreeOfParallelism = ChangesAtOnce },
            (id, _) =>
            {
                try
                {
                    work(id);
                }
                catch (Exception ex)
                {
                    Interlocked.CompareExchange(ref problem, ex, null);
                }
                return ValueTask.CompletedTask;
            });
        if (problem is not null)
        {
            throw problem;
        }
    }

    private sealed class DriveFileStream(OpenFile file) : Stream
    {
        private readonly long _length = (long)file.SizeBytes();

        public override bool CanRead => true;
        public override bool CanSeek => true;
        public override bool CanWrite => false;
        public override long Length => _length;
        public override long Position { get; set; }

        public override int Read(byte[] buffer, int offset, int count) => Read(buffer.AsSpan(offset, count));

        public override int Read(Span<byte> buffer)
        {
            if (Position >= _length || buffer.IsEmpty)
            {
                return 0;
            }
            byte[] part;
            try
            {
                part = file.Read((ulong)Position, (uint)buffer.Length);
            }
            catch (Exception ex) when (ex is DriveException or ObjectDisposedException)
            {
                // Also when it was closed while the player was still reading.
                throw new IOException("The video could not be read.", ex);
            }
            part.CopyTo(buffer);
            Position += part.Length;
            return part.Length;
        }

        public override long Seek(long offset, SeekOrigin origin) => Position = origin switch
        {
            SeekOrigin.Begin => offset,
            SeekOrigin.Current => Position + offset,
            _ => _length + offset,
        };

        public override void Flush()
        {
        }

        public override void SetLength(long value) => throw new NotSupportedException();

        public override void Write(byte[] buffer, int offset, int count) => throw new NotSupportedException();

        protected override void Dispose(bool disposing)
        {
            if (disposing)
            {
                file.Dispose();
            }
            base.Dispose(disposing);
        }
    }
}
