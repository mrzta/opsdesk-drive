using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace OpsDeskDrive.Services;

public sealed record DownloadNode(
    string NodeId,
    string? ParentId,
    string Name,
    bool IsDir,
    ulong SizeBytes = 0);

public sealed record FolderDownloadItem(
    DownloadNode Node,
    IReadOnlyList<FolderDownloadItem> Children);

public sealed record FolderDownloadProgress(
    int CompletedFiles,
    int TotalFiles,
    ulong CompletedBytes,
    ulong TotalBytes,
    string CurrentPath);

public sealed record FolderDownloadFailure(string RelativePath, string Reason);

public sealed record FolderDownloadResult(
    int FilesDownloaded,
    int FoldersCreated,
    int TotalFiles,
    IReadOnlyList<FolderDownloadFailure> Failures,
    bool Cancelled,
    bool SessionExpired);

/// <summary>
/// Saves selected files and folders outside the vault. The server's names are made safe for
/// Windows, duplicates and existing files get a number instead of being replaced, and every
/// path is checked to stay inside the chosen folder.
/// </summary>
public static class FolderDownloadService
{
    public const int MaxNameLength = 200;

    public static IReadOnlyList<FolderDownloadItem> BuildPlan(
        IReadOnlyList<DownloadNode> all,
        IReadOnlyList<DownloadNode> selected)
    {
        var byId = new Dictionary<string, DownloadNode>(StringComparer.OrdinalIgnoreCase);
        foreach (var node in all)
        {
            if (node.NodeId.Length > 0)
            {
                byId[node.NodeId] = node;
            }
        }
        foreach (var node in selected)
        {
            if (node.NodeId.Length > 0 && !byId.ContainsKey(node.NodeId))
            {
                byId[node.NodeId] = node;
            }
        }

        var children = new Dictionary<string, List<DownloadNode>>(StringComparer.OrdinalIgnoreCase);
        foreach (var node in byId.Values)
        {
            if (node.ParentId is string parentId &&
                byId.ContainsKey(parentId) &&
                !string.Equals(parentId, node.NodeId, StringComparison.OrdinalIgnoreCase))
            {
                if (!children.TryGetValue(parentId, out var list))
                {
                    list = new List<DownloadNode>();
                    children[parentId] = list;
                }
                list.Add(node);
            }
        }

        var roots = new List<FolderDownloadItem>();
        foreach (var node in SortNodes(selected))
        {
            roots.Add(BuildItem(node, children, new HashSet<string>(StringComparer.OrdinalIgnoreCase)));
        }
        return roots;
    }

    private static FolderDownloadItem BuildItem(
        DownloadNode node,
        Dictionary<string, List<DownloadNode>> children,
        HashSet<string> branch)
    {
        if (!node.IsDir)
        {
            return new FolderDownloadItem(node, Array.Empty<FolderDownloadItem>());
        }

        var items = new List<FolderDownloadItem>();
        if (branch.Add(node.NodeId))
        {
            if (children.TryGetValue(node.NodeId, out var childNodes))
            {
                foreach (var child in SortNodes(childNodes))
                {
                    items.Add(BuildItem(child, children, branch));
                }
            }
            branch.Remove(node.NodeId);
        }
        return new FolderDownloadItem(node, items);
    }

    private static IEnumerable<DownloadNode> SortNodes(IEnumerable<DownloadNode> nodes) =>
        nodes.OrderByDescending(node => node.IsDir)
            .ThenBy(node => node.Name, StringComparer.OrdinalIgnoreCase)
            .ThenBy(node => node.NodeId, StringComparer.Ordinal);

    public static int CountFiles(IReadOnlyList<FolderDownloadItem> items)
    {
        var count = 0;
        foreach (var item in items)
        {
            if (item.Node.IsDir)
            {
                count += CountFiles(item.Children);
            }
            else
            {
                count++;
            }
        }
        return count;
    }

    public static int CountFolders(IReadOnlyList<FolderDownloadItem> items)
    {
        var count = 0;
        foreach (var item in items)
        {
            if (item.Node.IsDir)
            {
                count += 1 + CountFolders(item.Children);
            }
        }
        return count;
    }

    public static ulong CountBytes(IReadOnlyList<FolderDownloadItem> items)
    {
        var total = 0UL;
        foreach (var item in items)
        {
            total = item.Node.IsDir
                ? AddSaturated(total, CountBytes(item.Children))
                : AddSaturated(total, item.Node.SizeBytes);
        }
        return total;
    }

    /// <summary>
    /// Downloads the planned items into <paramref name="destinationFolder"/>. One failed item
    /// does not stop the rest; the returned result lists everything that could not be saved.
    /// </summary>
    public static async Task<FolderDownloadResult> DownloadAsync(
        IReadOnlyList<FolderDownloadItem> items,
        string destinationFolder,
        Func<string, string, Task> downloadFile,
        IProgress<FolderDownloadProgress>? progress = null,
        Func<Exception, string>? describeError = null,
        Func<Exception, bool>? isUnauthorized = null,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(items);
        ArgumentNullException.ThrowIfNull(downloadFile);
        describeError ??= _ => "This item could not be saved.";
        isUnauthorized ??= _ => false;

        var root = Path.GetFullPath(destinationFolder);
        Directory.CreateDirectory(root);

        var totalFiles = CountFiles(items);
        var totalBytes = CountBytes(items);
        var failures = new List<FolderDownloadFailure>();
        var filesDownloaded = 0;
        var foldersCreated = 0;
        var completedFiles = 0;
        var completedBytes = 0UL;
        var cancelled = false;
        var sessionExpired = false;
        var stopped = false;

        void Report(string currentPath) =>
            progress?.Report(new FolderDownloadProgress(
                completedFiles,
                totalFiles,
                completedBytes,
                totalBytes,
                currentPath));

        Report(string.Empty);

        async Task VisitAsync(IReadOnlyList<FolderDownloadItem> nodes, string directory, string relativePrefix)
        {
            HashSet<string> taken;
            try
            {
                taken = TakenNames(directory);
            }
            catch (Exception ex)
            {
                if (isUnauthorized(ex))
                {
                    sessionExpired = true;
                    stopped = true;
                }
                failures.Add(new FolderDownloadFailure(
                    relativePrefix.Length == 0 ? directory : relativePrefix,
                    describeError(ex)));
                return;
            }

            foreach (var item in nodes)
            {
                if (stopped)
                {
                    return;
                }
                if (cancellationToken.IsCancellationRequested)
                {
                    cancelled = true;
                    stopped = true;
                    return;
                }

                var node = item.Node;
                string chosenName;
                try
                {
                    chosenName = AllocateName(node.Name, directory, root, taken, node.IsDir);
                }
                catch (Exception ex)
                {
                    if (isUnauthorized(ex))
                    {
                        sessionExpired = true;
                        stopped = true;
                    }
                    failures.Add(new FolderDownloadFailure(
                        CombineRelative(relativePrefix, SafeName(node.Name)),
                        describeError(ex)));
                    if (stopped)
                    {
                        return;
                    }
                    continue;
                }

                var fullPath = Path.Combine(directory, chosenName);
                var relativePath = CombineRelative(relativePrefix, chosenName);
                if (node.IsDir)
                {
                    try
                    {
                        if (!IsInsideFolder(root, fullPath))
                        {
                            throw new InvalidOperationException(
                                "This folder name cannot be saved inside the chosen folder.");
                        }
                        Directory.CreateDirectory(fullPath);
                        foldersCreated++;
                    }
                    catch (Exception ex)
                    {
                        if (isUnauthorized(ex))
                        {
                            sessionExpired = true;
                            stopped = true;
                        }
                        failures.Add(new FolderDownloadFailure(relativePath, describeError(ex)));
                        if (stopped)
                        {
                            return;
                        }
                        continue;
                    }

                    await VisitAsync(item.Children, fullPath, relativePath);
                }
                else
                {
                    Report(relativePath);
                    Exception? failure = null;
                    try
                    {
                        if (!IsInsideFolder(root, fullPath))
                        {
                            throw new InvalidOperationException(
                                "This file name cannot be saved inside the chosen folder.");
                        }
                        await downloadFile(node.NodeId, fullPath);
                    }
                    catch (Exception ex)
                    {
                        if (isUnauthorized(ex))
                        {
                            sessionExpired = true;
                            stopped = true;
                            failures.Add(new FolderDownloadFailure(relativePath, describeError(ex)));
                            Report(string.Empty);
                            return;
                        }
                        failure = ex;
                    }

                    completedFiles++;
                    completedBytes = AddSaturated(completedBytes, node.SizeBytes);
                    if (failure is null)
                    {
                        filesDownloaded++;
                    }
                    else
                    {
                        failures.Add(new FolderDownloadFailure(relativePath, describeError(failure)));
                    }
                    Report(string.Empty);
                }
            }
        }

        await VisitAsync(items, root, string.Empty);
        return new FolderDownloadResult(
            filesDownloaded,
            foldersCreated,
            totalFiles,
            failures,
            cancelled,
            sessionExpired);
    }

    private static string AllocateName(
        string rawName,
        string directory,
        string root,
        ISet<string> taken,
        bool isDirectory)
    {
        for (var attempt = 0; attempt < 100_000; attempt++)
        {
            var candidate = FreeName(rawName, taken);
            taken.Add(Fold(candidate));
            var path = Path.Combine(directory, candidate);
            if (!IsInsideFolder(root, path))
            {
                throw new InvalidOperationException(
                    "This item cannot be saved outside the chosen folder.");
            }
            // The downloader writes a temporary "<name>.tmp" file before renaming it.
            if (!Path.Exists(path) && (isDirectory || !Path.Exists(path + ".tmp")))
            {
                return candidate;
            }
        }
        throw new InvalidOperationException("A free name could not be found in the chosen folder.");
    }

    public static bool IsInsideFolder(string folder, string path)
    {
        var root = Path.GetFullPath(folder);
        var full = Path.GetFullPath(path);
        var prefix = root.EndsWith(Path.DirectorySeparatorChar)
            ? root
            : root + Path.DirectorySeparatorChar;
        return full.StartsWith(prefix, StringComparison.OrdinalIgnoreCase);
    }

    private static HashSet<string> TakenNames(string directory)
    {
        var taken = new HashSet<string>(StringComparer.Ordinal);
        if (!Directory.Exists(directory))
        {
            return taken;
        }
        foreach (var entry in Directory.EnumerateFileSystemEntries(directory))
        {
            var name = Path.GetFileName(entry);
            if (name.Length > 0)
            {
                taken.Add(Fold(name));
            }
        }
        return taken;
    }

    private static string CombineRelative(string prefix, string name) =>
        prefix.Length == 0 ? name : prefix + Path.DirectorySeparatorChar + name;

    private static ulong AddSaturated(ulong left, ulong right) =>
        ulong.MaxValue - left < right ? ulong.MaxValue : left + right;

    // -------------------------------------------------------------------------
    // Windows-safe names, following crates/drive-sync/src/names.rs
    // -------------------------------------------------------------------------

    /// <summary>
    /// A valid Windows file name as close to <paramref name="name"/> as possible. It never
    /// contains a path separator and is never "." or "..", so it stays in its folder.
    /// </summary>
    public static string SafeName(string? name)
    {
        var raw = name ?? string.Empty;
        var builder = new StringBuilder(raw.Length);
        foreach (var c in raw)
        {
            var invalid = (c is '<' or '>' or ':' or '"' or '/' or '\\' or '|' or '?' or '*')
                || char.IsControl(c);
            builder.Append(invalid ? '_' : c);
        }

        var result = Shorten(builder.ToString(), MaxNameLength).TrimEnd('.', ' ');
        if (result.Length == 0 || IsReserved(result))
        {
            result = "_" + result;
        }
        return result;
    }

    /// <summary>Cut to <paramref name="max"/> UTF-16 units, keeping the extension when sensible.</summary>
    private static string Shorten(string name, int max)
    {
        if (name.Length <= max)
        {
            return name;
        }

        var (stem, extension) = Split(name);
        if (extension.Length >= 20)
        {
            (stem, extension) = (name, string.Empty);
        }

        var budget = Math.Max(0, max - extension.Length);
        var kept = new StringBuilder();
        foreach (var rune in stem.EnumerateRunes())
        {
            var units = rune.Utf16SequenceLength;
            if (units > budget)
            {
                break;
            }
            kept.Append(rune.ToString());
            budget -= units;
        }
        return kept.ToString() + extension;
    }

    /// <summary>Whether Windows treats the name as a device, whatever its extension.</summary>
    private static bool IsReserved(string name)
    {
        var (stem, _) = Split(name);
        var dot = stem.IndexOf('.');
        var device = (dot >= 0 ? stem[..dot] : stem).TrimEnd();
        if (device.Equals("CON", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("PRN", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("AUX", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("NUL", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("CONIN$", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("CONOUT$", StringComparison.OrdinalIgnoreCase))
        {
            return true;
        }

        var runes = device.EnumerateRunes().ToArray();
        if (runes.Length != 4)
        {
            return false;
        }
        var firstThree = string.Concat(runes[..3].Select(rune => rune.ToString()));
        var isComOrLpt = firstThree.Equals("COM", StringComparison.OrdinalIgnoreCase) ||
            firstThree.Equals("LPT", StringComparison.OrdinalIgnoreCase);
        var last = runes[3].Value;
        return isComOrLpt &&
            ((last >= '0' && last <= '9') ||
             last == 0x00B9 || last == 0x00B2 || last == 0x00B3);
    }

    /// <summary>
    /// The form in which names are compared: names with the same result cannot share a folder.
    /// Single characters are uppercased; characters whose uppercase is longer are left alone.
    /// </summary>
    public static string Fold(string name)
    {
        var builder = new StringBuilder(name.Length);
        foreach (var c in name)
        {
            builder.Append(char.ToUpperInvariant(c));
        }
        return builder.ToString();
    }

    /// <summary>
    /// <see cref="SafeName"/>, with " (2)", " (3)"... added if <paramref name="taken"/>
    /// (folded names) already has it.
    /// </summary>
    public static string FreeName(string? name, ISet<string> taken)
    {
        var baseName = SafeName(name);
        var (stem, extension) = Split(baseName);
        for (var number = 1; ; number++)
        {
            var candidate = number == 1
                ? baseName
                : $"{stem} ({number}){extension}";
            if (!taken.Contains(Fold(candidate)))
            {
                return candidate;
            }
        }
    }

    private static (string Stem, string Extension) Split(string name)
    {
        var dot = name.LastIndexOf('.');
        return dot > 0 ? (name[..dot], name[dot..]) : (name, string.Empty);
    }
}
