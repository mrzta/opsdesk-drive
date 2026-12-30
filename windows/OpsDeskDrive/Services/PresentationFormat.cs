namespace OpsDeskDrive.Services;

public static class PresentationFormat
{
    /// <summary>In the units File Explorer uses.</summary>
    public static string FormatBytes(ulong bytes)
    {
        const double KB = 1024.0;
        return bytes switch
        {
            >= 1UL << 40 => $"{bytes / (KB * KB * KB * KB):0.##} TB",
            >= 1UL << 30 => $"{bytes / (KB * KB * KB):0.##} GB",
            >= 1UL << 20 => $"{bytes / (KB * KB):0.#} MB",
            >= 1UL << 10 => $"{bytes / KB:0} KB",
            1 => "1 byte",
            _ => $"{bytes} bytes",
        };
    }

    /// <summary>Such as 6 Jan 2027, 14:30, with the clock as this PC shows it.</summary>
    public static string FormatUnixDate(long unixSeconds) =>
        $"{DateTimeOffset.FromUnixTimeSeconds(unixSeconds).ToLocalTime():d MMM yyyy}, {FormatTime(unixSeconds)}";

    public static string FormatTime(long unixSeconds) =>
        $"{DateTimeOffset.FromUnixTimeSeconds(unixSeconds).ToLocalTime():t}";

    /// <summary>The heading above everything of one day.</summary>
    public static string DayTitle(DateTime day, DateTime today) =>
        day == today ? "Today"
        : day == today.AddDays(-1) ? "Yesterday"
        : $"{day:D}";

    /// <summary>The folder something is in, from its whole path in the drive.</summary>
    public static string FolderOf(string path)
    {
        var parts = path.Split('/', StringSplitOptions.RemoveEmptyEntries);
        return string.Join(" / ", parts.SkipLast(1).Prepend("My Drive"));
    }

    public static string FormatDaysLeft(long expiresAtUnix, long nowUnix)
    {
        if (expiresAtUnix == long.MaxValue)
        {
            return "Kept until you delete it";
        }
        // A day that has begun counts as a day.
        var remaining = (long)Math.Ceiling(Math.Max(0, expiresAtUnix - nowUnix) / 86400.0);
        return remaining == 1 ? "1 day left" : $"{remaining} days left";
    }

    /// <summary>Empty for a server from before it could make backups, which does not say.</summary>
    public static string ServerBackup(bool? on, DateTimeOffset? last, DateTimeOffset now)
    {
        if (on is null)
        {
            return string.Empty;
        }
        if (on == false)
        {
            return "The server makes no backups";
        }
        if (last is null)
        {
            return "The server has not made a backup yet";
        }
        var age = now - last.Value;
        return age.TotalHours < 1 ? "Server backed up just now"
            : age.TotalHours < 2 ? "Server backed up an hour ago"
            : age.TotalDays < 1 ? $"Server backed up {(int)age.TotalHours} hours ago"
            : age.TotalDays < 2 ? "Server backed up yesterday"
            : $"Last server backup was {(int)age.TotalDays} days ago";
    }
}
