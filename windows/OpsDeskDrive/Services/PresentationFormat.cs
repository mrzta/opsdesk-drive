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
}
