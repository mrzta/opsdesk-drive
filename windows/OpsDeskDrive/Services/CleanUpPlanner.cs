namespace OpsDeskDrive.Services;

public sealed record CleanUpFile(
    string NodeId,
    string Name,
    string Folder,
    ulong SizeBytes,
    ulong Version);

public sealed record DuplicateFileGroup(
    string Name,
    ulong SizeBytes,
    IReadOnlyList<CleanUpFile> Files);

/// <summary>Picks out the files worth looking at when storage is running low.</summary>
public static class CleanUpPlanner
{
    public const int LargestFileLimit = 25;

    public static IReadOnlyList<CleanUpFile> LargestFiles(
        IEnumerable<CleanUpFile> files,
        int limit = LargestFileLimit)
    {
        if (limit <= 0)
        {
            return [];
        }

        return files
            .OrderByDescending(file => file.SizeBytes)
            .ThenBy(file => file.Folder, StringComparer.CurrentCultureIgnoreCase)
            .ThenBy(file => file.Name, StringComparer.CurrentCultureIgnoreCase)
            .Take(limit)
            .ToList();
    }

    /// <summary>Files with the same name and size. Contents are not checked here.</summary>
    public static IReadOnlyList<DuplicateFileGroup> FindDuplicates(IEnumerable<CleanUpFile> files)
    {
        return files
            .GroupBy(file => new DuplicateKey(file.Name, file.SizeBytes), DuplicateKeyComparer.Instance)
            .Where(group => group.Count() > 1)
            .Select(group => new DuplicateFileGroup(
                group.First().Name,
                group.Key.SizeBytes,
                group
                    .OrderBy(file => file.Folder, StringComparer.CurrentCultureIgnoreCase)
                    .ThenBy(file => file.Name, StringComparer.CurrentCultureIgnoreCase)
                    .ToList()))
            .OrderByDescending(group => group.SizeBytes)
            .ThenByDescending(group => group.Files.Count)
            .ThenBy(group => group.Name, StringComparer.CurrentCultureIgnoreCase)
            .ToList();
    }

    private sealed record DuplicateKey(string Name, ulong SizeBytes);

    private sealed class DuplicateKeyComparer : IEqualityComparer<DuplicateKey>
    {
        public static readonly DuplicateKeyComparer Instance = new();

        public bool Equals(DuplicateKey? left, DuplicateKey? right) =>
            left is not null &&
            right is not null &&
            left.SizeBytes == right.SizeBytes &&
            string.Equals(left.Name, right.Name, StringComparison.OrdinalIgnoreCase);

        public int GetHashCode(DuplicateKey key) =>
            HashCode.Combine(key.SizeBytes, StringComparer.OrdinalIgnoreCase.GetHashCode(key.Name));
    }
}
