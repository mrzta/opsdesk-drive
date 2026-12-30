namespace OpsDeskDrive.Services;

/// <summary>Names for files that are uploaded together into one folder.</summary>
public static class UploadNames
{
    /// <summary>
    /// The first file of a name keeps it, and becomes the next version of what has it in the drive. The
    /// others get names that are free, as they would replace the first one.
    /// </summary>
    /// <param name="there">What the folder in the drive holds already.</param>
    public static IReadOnlyList<string> Distinct(IReadOnlyList<string> names, IEnumerable<string> there)
    {
        var taken = new HashSet<string>(there.Select(Key), StringComparer.Ordinal);
        var given = new HashSet<string>(StringComparer.Ordinal);
        var result = new List<string>(names.Count);
        foreach (var name in names)
        {
            var free = name;
            for (var number = 2; given.Contains(Key(free)) || (number > 2 && taken.Contains(Key(free))); number++)
            {
                free = $"{Path.GetFileNameWithoutExtension(name)} ({number}){Path.GetExtension(name)}";
            }
            given.Add(Key(free));
            result.Add(free);
        }
        return result;
    }

    /// <summary>The drive takes names with the same key for the same name.</summary>
    private static string Key(string name) => name.Trim().ToLowerInvariant();
}
