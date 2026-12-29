namespace OpsDeskDrive.Services;

public static class PresentationFormat
{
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

    public static string FormatUnixDate(long unixSeconds)
    {
        return DateTimeOffset.FromUnixTimeSeconds(unixSeconds)
            .ToLocalTime()
            .ToString("yyyy-MM-dd HH:mm:ss");
    }

    public static string FormatDaysLeft(long expiresAtUnix, long nowUnix)
    {
        if (expiresAtUnix == long.MaxValue)
        {
            return "Never";
        }
        var remaining = (expiresAtUnix - nowUnix) / 86400;
        return remaining > 0 ? remaining.ToString() : "Today";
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
