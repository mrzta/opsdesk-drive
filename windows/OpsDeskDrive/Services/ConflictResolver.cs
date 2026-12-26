using System.Text;
using OpsDeskDrive.Models;

namespace OpsDeskDrive.Services;

/// <summary>A "(conflicting copy)" and the original it was copied from, when that file still exists.</summary>
public sealed record ConflictPair(
    DriveItemViewModel ConflictingCopy,
    DriveItemViewModel? Original,
    string OriginalName);

/// <summary>
/// Finds the conflict copies made by the File Explorer sync and pairs each one with its original.
/// The sync inserts " (conflicting copy)" before the extension, and adds " (2)", " (3)" and so on
/// when another copy already has that name.
/// </summary>
public static class ConflictResolver
{
    public const string Marker = " (conflicting copy)";
    private const int MaxNameLength = 200;

    public static bool TryGetOriginalName(string name, out string originalName)
    {
        originalName = name;
        if (string.IsNullOrEmpty(name))
        {
            return false;
        }

        var dot = name.LastIndexOf('.');
        var stem = dot > 0 ? name[..dot] : name;
        var extension = dot > 0 ? name[dot..] : string.Empty;
        var marker = stem.LastIndexOf(Marker, StringComparison.OrdinalIgnoreCase);
        if (marker <= 0)
        {
            return false;
        }

        var tail = stem[(marker + Marker.Length)..];
        if (tail.Length > 0 && !IsNumberSuffix(tail))
        {
            return false;
        }

        originalName = stem[..marker] + extension;
        return true;
    }

    public static IReadOnlyList<ConflictPair> FindPairs(IEnumerable<DriveItemViewModel> nodes)
    {
        var files = nodes.Where(node => !node.IsDir).ToList();
        var byName = new Dictionary<string, List<DriveItemViewModel>>(StringComparer.OrdinalIgnoreCase);
        foreach (var file in files)
        {
            var key = Key(file.ParentId, SafeName(file.Name));
            if (!byName.TryGetValue(key, out var matches))
            {
                matches = new List<DriveItemViewModel>();
                byName[key] = matches;
            }
            matches.Add(file);
        }

        var pairs = new List<ConflictPair>();
        foreach (var file in files)
        {
            if (!TryGetOriginalName(file.Name, out var originalName))
            {
                continue;
            }

            DriveItemViewModel? original = null;
            if (byName.TryGetValue(Key(file.ParentId, SafeName(originalName)), out var candidates))
            {
                var others = candidates.Where(candidate => candidate.NodeId != file.NodeId).ToList();
                original = others.FirstOrDefault(candidate => !TryGetOriginalName(candidate.Name, out _))
                    ?? others.FirstOrDefault();
            }

            pairs.Add(new ConflictPair(file, original, originalName));
        }

        return pairs
            .OrderBy(pair => pair.ConflictingCopy.Path, StringComparer.OrdinalIgnoreCase)
            .ToList();
    }

    private static bool IsNumberSuffix(string tail)
    {
        if (tail.Length < 4 || tail[0] != ' ' || tail[1] != '(' || tail[^1] != ')')
        {
            return false;
        }

        var digits = tail.AsSpan(2, tail.Length - 3);
        foreach (var c in digits)
        {
            if (c < '0' || c > '9')
            {
                return false;
            }
        }
        return true;
    }

    private static string Key(string? parentId, string name) =>
        (parentId ?? string.Empty) + "\u001f" + name;

    // The sync stores the conflict copy under the name Windows shows locally, so the original's
    // stored name has to be put through the same Windows-safe form before comparing them.
    private static string SafeName(string name)
    {
        var builder = new StringBuilder(name.Length);
        foreach (var c in name)
        {
            var invalid = (c is '<' or '>' or ':' or '"' or '/' or '\\' or '|' or '?' or '*')
                || char.IsControl(c);
            builder.Append(invalid ? '_' : c);
        }

        var safe = Shorten(builder.ToString(), MaxNameLength).TrimEnd('.', ' ');
        if (safe.Length == 0 || IsReserved(safe))
        {
            safe = "_" + safe;
        }
        return safe;
    }

    private static string Shorten(string name, int max)
    {
        if (name.Length <= max)
        {
            return name;
        }

        var dot = name.LastIndexOf('.');
        var stem = dot > 0 ? name[..dot] : name;
        var extension = dot > 0 ? name[dot..] : string.Empty;
        if (extension.Length >= 20)
        {
            stem = name;
            extension = string.Empty;
        }

        var budget = Math.Max(0, max - extension.Length);
        return stem[..Math.Min(stem.Length, budget)] + extension;
    }

    private static bool IsReserved(string name)
    {
        var dot = name.LastIndexOf('.');
        var stem = dot > 0 ? name[..dot] : name;
        var device = stem.Split('.')[0].TrimEnd();
        if (device.Equals("CON", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("PRN", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("AUX", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("NUL", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("CONIN$", StringComparison.OrdinalIgnoreCase) ||
            device.Equals("CONOUT$", StringComparison.OrdinalIgnoreCase))
        {
            return true;
        }

        return device.Length == 4 &&
            (device.StartsWith("COM", StringComparison.OrdinalIgnoreCase) ||
             device.StartsWith("LPT", StringComparison.OrdinalIgnoreCase)) &&
            "0123456789¹²³".Contains(device[3]);
    }
}
