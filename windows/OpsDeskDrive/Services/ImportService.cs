using System.ComponentModel;
using System.Runtime.InteropServices;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public sealed record ImportFile(
    string FullPath,
    string RelativePath,
    string FileName,
    ulong SizeBytes,
    bool IsOnlineOnly);

public sealed record ImportScanResult(
    string RootPath,
    IReadOnlyList<ImportFile> Files,
    IReadOnlyList<ImportFile> OnlineOnlyFiles,
    ulong TotalBytes,
    ulong OnlineOnlyBytes,
    IReadOnlyList<string> UnreadableFolders);

public enum ImportItemOutcome
{
    Imported,
    Skipped,
    Failed,
}

public sealed record ImportItemResult(
    string RelativePath,
    ulong SizeBytes,
    ImportItemOutcome Outcome,
    string Message);

public sealed record ImportProgress(
    int CompletedFiles,
    int TotalFiles,
    ulong CompletedBytes,
    ulong TotalBytes,
    string CurrentPath);

public sealed record ImportRunSummary(
    int Imported,
    int Skipped,
    int Failed,
    ulong BytesProcessed);

/// <summary>Pauses an import between files without holding a UI thread.</summary>
public sealed class ImportPauseGate
{
    private readonly object _gate = new();
    private TaskCompletionSource _resume = Completed();
    private bool _paused;

    public bool IsPaused
    {
        get
        {
            lock (_gate)
            {
                return _paused;
            }
        }
    }

    public void Pause()
    {
        lock (_gate)
        {
            if (_paused)
            {
                return;
            }
            _paused = true;
            _resume = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        }
    }

    public void Resume()
    {
        TaskCompletionSource? toRelease;
        lock (_gate)
        {
            if (!_paused)
            {
                return;
            }
            _paused = false;
            toRelease = _resume;
        }
        toRelease.TrySetResult();
    }

    public Task WaitIfPausedAsync(CancellationToken cancellationToken)
    {
        Task task;
        lock (_gate)
        {
            task = _resume.Task;
        }
        return task.WaitAsync(cancellationToken);
    }

    private static TaskCompletionSource Completed()
    {
        var source = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        source.SetResult();
        return source;
    }
}

/// <summary>
/// Counts and copies a local folder into the encrypted drive. Scanning reads only directory
/// metadata, so online-only cloud files are not downloaded until the import actually reads them.
/// </summary>
public static class ImportService
{
    private const uint IoReparseTagMountPoint = 0xA0000003;
    private const uint IoReparseTagSymlink = 0xA000000C;
    private const uint CloudReparseTagBase = 0x9000001A;
    private const uint CloudReparseTagMask = 0xFFFF0FFF;
    private const int ErrorFileNotFound = 2;
    private const int ErrorPathNotFound = 3;
    private const int ErrorNoMoreFiles = 18;

    private static readonly IntPtr InvalidHandleValue = new(-1);

    public static ImportScanResult Scan(string folderPath)
    {
        var root = Path.GetFullPath(folderPath);
        if (!Directory.Exists(root))
        {
            throw new DirectoryNotFoundException(File.Exists(root)
                ? "Choose a folder, not a file."
                : "This folder could not be found.");
        }

        var files = new List<ImportFile>();
        var unreadable = new List<string>();
        var pending = new Stack<string>();
        pending.Push(root);

        while (pending.Count > 0)
        {
            var directory = pending.Pop();
            List<FoundEntry> entries;
            try
            {
                entries = ReadDirectory(directory);
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            {
                if (string.Equals(directory, root, StringComparison.OrdinalIgnoreCase))
                {
                    throw new IOException("Could not read this folder. Check that you can open it.", ex);
                }
                unreadable.Add(Path.GetRelativePath(root, directory));
                continue;
            }

            foreach (var entry in entries)
            {
                var fullPath = Path.Combine(directory, entry.Name);
                var isDirectory = (entry.Attributes & FileAttributes.Directory) != 0;
                var isReparse = (entry.Attributes & FileAttributes.ReparsePoint) != 0;

                if (isDirectory)
                {
                    // Junctions and symbolic links can escape the chosen folder or form a loop.
                    if (isReparse && IsLinkReparseTag(entry.ReparseTag))
                    {
                        continue;
                    }
                    pending.Push(fullPath);
                    continue;
                }

                if (isReparse && IsLinkReparseTag(entry.ReparseTag))
                {
                    continue;
                }

                files.Add(new ImportFile(
                    fullPath,
                    Path.GetRelativePath(root, fullPath),
                    entry.Name,
                    entry.SizeBytes,
                    IsOnlineOnly(entry.Attributes, entry.ReparseTag)));
            }
        }

        files.Sort((left, right) =>
            StringComparer.OrdinalIgnoreCase.Compare(left.RelativePath, right.RelativePath));

        ulong totalBytes = 0;
        ulong onlineOnlyBytes = 0;
        var onlineOnly = new List<ImportFile>();
        foreach (var file in files)
        {
            totalBytes += file.SizeBytes;
            if (file.IsOnlineOnly)
            {
                onlineOnlyBytes += file.SizeBytes;
                onlineOnly.Add(file);
            }
        }

        return new ImportScanResult(
            root,
            files,
            onlineOnly,
            totalBytes,
            onlineOnlyBytes,
            unreadable);
    }

    public static async Task<ImportRunSummary> RunAsync(
        DriveVaultService vault,
        ImportScanResult scan,
        ImportPauseGate pause,
        IProgress<ImportProgress>? progress,
        IProgress<ImportItemResult>? results,
        CancellationToken cancellationToken)
    {
        var knownNodeIds = new HashSet<string>(StringComparer.Ordinal);
        var existingEmptyRootNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase);

        if (scan.Files.Count > 0)
        {
            foreach (var node in await vault.ListNodesAsync())
            {
                if (node.IsDir)
                {
                    continue;
                }
                knownNodeIds.Add(node.NodeId);
                if (node.SizeBytes == 0 && node.ParentId is null)
                {
                    existingEmptyRootNames.Add(node.Name);
                }
            }
        }

        var imported = 0;
        var skipped = 0;
        var failed = 0;
        ulong bytesProcessed = 0;
        var totalFiles = scan.Files.Count;
        var totalBytes = scan.TotalBytes;

        for (var index = 0; index < totalFiles; index++)
        {
            cancellationToken.ThrowIfCancellationRequested();
            await pause.WaitIfPausedAsync(cancellationToken);
            cancellationToken.ThrowIfCancellationRequested();

            var file = scan.Files[index];
            progress?.Report(new ImportProgress(
                index,
                totalFiles,
                bytesProcessed,
                totalBytes,
                file.RelativePath));

            ImportItemOutcome outcome;
            string message;

            if (file.SizeBytes == 0 && existingEmptyRootNames.Contains(file.FileName))
            {
                skipped++;
                outcome = ImportItemOutcome.Skipped;
                message = "Already in your drive with the same contents";
            }
            else
            {
                try
                {
                    // Resume uploads use content-derived node IDs, so the server skips chunks and
                    // returns an existing file when the same contents are already stored.
                    var upload = await vault.UploadFileAsync(
                        file.FullPath,
                        file.FileName,
                        mimeType: string.Empty,
                        parentId: null,
                        resume: true);

                    if (knownNodeIds.Add(upload.NodeId))
                    {
                        imported++;
                        if (file.SizeBytes == 0)
                        {
                            existingEmptyRootNames.Add(file.FileName);
                        }
                        outcome = ImportItemOutcome.Imported;
                        message = "Copied into your drive";
                    }
                    else
                    {
                        skipped++;
                        outcome = ImportItemOutcome.Skipped;
                        message = "Already in your drive with the same contents";
                    }
                }
                catch (DriveException.InvalidArgument ex) when (IsDuplicateContent(ex))
                {
                    skipped++;
                    outcome = ImportItemOutcome.Skipped;
                    message = "Already in your drive with the same contents";
                }
                catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
                {
                    results?.Report(new ImportItemResult(
                        file.RelativePath,
                        file.SizeBytes,
                        ImportItemOutcome.Failed,
                        "Sign in again to finish importing"));
                    throw;
                }
                catch (Exception ex)
                {
                    failed++;
                    outcome = ImportItemOutcome.Failed;
                    message = FormatError(ex);
                }
            }

            bytesProcessed += file.SizeBytes;
            results?.Report(new ImportItemResult(
                file.RelativePath,
                file.SizeBytes,
                outcome,
                message));
            progress?.Report(new ImportProgress(
                index + 1,
                totalFiles,
                bytesProcessed,
                totalBytes,
                string.Empty));
        }

        return new ImportRunSummary(imported, skipped, failed, bytesProcessed);
    }

    /// <summary>Plain-language failure text for the import list, without server ids or internals.</summary>
    public static string FormatError(Exception ex) => ex switch
    {
        DriveException.Unauthorized => "Your session expired. Sign in again to finish importing.",
        DriveException.NotFound => "This file or the drive could not be found.",
        DriveException.Crypto => "This file could not be encrypted before copying.",
        DriveException.Integrity => "This file did not pass its safety check.",
        DriveException.Network => "Could not reach the server. Check your connection and try again.",
        DriveException.Server => "The server could not save this file. It may already be in another folder or have changed at the same time.",
        DriveException.InvalidArgument => "This file could not be copied with the details given.",
        DriveException.KeystoreAlreadyExists => "This drive is not ready for copying files.",
        DriveException.Io => "This file could not be read. If it is online-only, check that it finished downloading.",
        _ => "This file could not be copied.",
    };

    public static string FormatBytes(ulong bytes)
    {
        const double KiB = 1024.0;
        const double MiB = KiB * 1024.0;
        const double GiB = MiB * 1024.0;

        return bytes switch
        {
            >= (ulong)GiB => $"{bytes / GiB:F2} GiB",
            >= (ulong)MiB => $"{bytes / MiB:F2} MiB",
            >= (ulong)KiB => $"{bytes / KiB:F1} KiB",
            _ => $"{bytes} B",
        };
    }

    private static bool IsDuplicateContent(DriveException.InvalidArgument ex) =>
        ex.message.Contains("identical content is already stored", StringComparison.Ordinal);

    private static bool IsLinkReparseTag(uint tag) =>
        tag == IoReparseTagMountPoint || tag == IoReparseTagSymlink;

    private static bool IsCloudReparseTag(uint tag) =>
        (tag & CloudReparseTagMask) == CloudReparseTagBase;

    private static bool IsOnlineOnly(FileAttributes attributes, uint reparseTag)
    {
        const FileAttributes recallOnOpen = (FileAttributes)0x00040000;
        const FileAttributes recallOnDataAccess = (FileAttributes)0x00400000;
        if ((attributes & (FileAttributes.Offline | recallOnOpen | recallOnDataAccess)) != 0)
        {
            return true;
        }
        return (attributes & FileAttributes.ReparsePoint) != 0 && IsCloudReparseTag(reparseTag);
    }

    private static List<FoundEntry> ReadDirectory(string directory)
    {
        var entries = new List<FoundEntry>();
        var handle = FindFirstFileW(ToNativePath(Path.Combine(directory, "*")), out var data);
        if (handle == InvalidHandleValue)
        {
            var error = Marshal.GetLastWin32Error();
            if (error is ErrorFileNotFound or ErrorPathNotFound or ErrorNoMoreFiles)
            {
                return entries;
            }
            throw new IOException($"Could not read the folder ({new Win32Exception(error).Message}).");
        }

        try
        {
            do
            {
                if (string.IsNullOrEmpty(data.FileName) || data.FileName is "." or "..")
                {
                    continue;
                }
                entries.Add(new FoundEntry(
                    data.FileName,
                    (FileAttributes)data.FileAttributes,
                    data.Reserved0,
                    ((ulong)data.FileSizeHigh << 32) | data.FileSizeLow));
            }
            while (FindNextFileW(handle, out data));

            var nextError = Marshal.GetLastWin32Error();
            if (nextError != ErrorNoMoreFiles &&
                nextError != ErrorFileNotFound &&
                nextError != ErrorPathNotFound)
            {
                throw new IOException($"Could not finish reading the folder ({new Win32Exception(nextError).Message}).");
            }
        }
        finally
        {
            FindClose(handle);
        }

        return entries;
    }

    private static string ToNativePath(string path)
    {
        if (path.Length < 248 || path.StartsWith(@"\\?\", StringComparison.Ordinal))
        {
            return path;
        }
        return path.StartsWith(@"\\", StringComparison.Ordinal)
            ? @"\\?\UNC\" + path[2..]
            : @"\\?\" + path;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr FindFirstFileW(string lpFileName, out Win32FindData lpFindFileData);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool FindNextFileW(IntPtr hFindFile, out Win32FindData lpFindFileData);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool FindClose(IntPtr hFindFile);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct Win32FindData
    {
        public uint FileAttributes;
        public FileTime CreationTime;
        public FileTime LastAccessTime;
        public FileTime LastWriteTime;
        public uint FileSizeHigh;
        public uint FileSizeLow;
        public uint Reserved0;
        public uint Reserved1;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string FileName;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 14)]
        public string AlternateFileName;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FileTime
    {
        public uint Low;
        public uint High;
    }

    private readonly record struct FoundEntry(
        string Name,
        FileAttributes Attributes,
        uint ReparseTag,
        ulong SizeBytes);
}
