namespace OpsDeskDrive.Services;

/// <summary>
/// Plain rules for file requests: the same limits the server enforces, and the end-of-day choice.
/// </summary>
public static class FileRequestRules
{
    public const ulong MaxFileBytes = 1UL << 40;
    public const uint MaxFiles = 10_000;
    private const double MiB = 1024.0 * 1024.0;

    public static string? CheckLimits(
        double sizeMb,
        double files,
        out ulong maxFileBytes,
        out uint maxFiles)
    {
        maxFileBytes = 0;
        maxFiles = 0;

        if (double.IsNaN(sizeMb) || double.IsInfinity(sizeMb) ||
            sizeMb < 1 || sizeMb > MaxFileBytes / MiB)
        {
            return "Enter a largest file size between 1 and 1,048,576 MB.";
        }
        if (double.IsNaN(files) || double.IsInfinity(files) ||
            files < 1 || files > MaxFiles || Math.Floor(files) != files)
        {
            return $"Enter a whole number of files between 1 and {MaxFiles:N0}.";
        }

        var bytes = Math.Round(sizeMb * MiB, MidpointRounding.AwayFromZero);
        if (bytes < 1 || bytes > MaxFileBytes)
        {
            return "Enter a largest file size between 1 and 1,048,576 MB.";
        }
        maxFileBytes = (ulong)bytes;
        maxFiles = (uint)files;
        return null;
    }

    public static string? CheckEndDate(DateTimeOffset? date, DateTimeOffset now)
    {
        if (date is null)
        {
            return null;
        }
        var end = EndOfDayUnix(date);
        return end <= now.ToUnixTimeSeconds()
            ? "Choose today or a later date for the end date."
            : null;
    }

    /// <summary>The chosen calendar day ends at 23:59:59 local time.</summary>
    public static long? EndOfDayUnix(DateTimeOffset? date)
    {
        if (date is null)
        {
            return null;
        }
        var localEnd = new DateTimeOffset(date.Value.Date.AddDays(1).AddSeconds(-1));
        return localEnd.ToUnixTimeSeconds();
    }
}
