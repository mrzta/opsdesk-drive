using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>The words and numbers of the People page.</summary>
public static class PeopleFormat
{
    private const double Gigabyte = 1024.0 * 1024.0 * 1024.0;

    public static string Bytes(ulong bytes) =>
        bytes >= 1UL << 40 ? $"{bytes / (Gigabyte * 1024.0):0.##} TB"
        : bytes >= 1UL << 30 ? $"{bytes / Gigabyte:0.##} GB"
        : bytes >= 1UL << 20 ? $"{bytes / (1024.0 * 1024.0):0.#} MB"
        : bytes >= 1UL << 10 ? $"{bytes / 1024.0:0} KB"
        : $"{bytes} bytes";

    public static string Bytes(long bytes) => Bytes((ulong)Math.Max(0, bytes));

    /// <summary>What was typed as a limit in GB. Nothing means no limit; false if it is not a number.</summary>
    public static bool TryParseLimit(string? text, out ulong? bytes)
    {
        bytes = null;
        var typed = (text ?? string.Empty).Trim();
        if (typed.Length == 0)
        {
            return true;
        }
        if (!double.TryParse(
                typed.Replace(',', '.'),
                System.Globalization.NumberStyles.AllowDecimalPoint,
                System.Globalization.CultureInfo.InvariantCulture,
                out var gigabytes) ||
            gigabytes is <= 0 or > 1_000_000)
        {
            return false;
        }
        bytes = (ulong)(gigabytes * Gigabyte);
        return true;
    }

    public static string LimitInGigabytes(ulong? bytes) =>
        bytes is { } limit ? (limit / Gigabyte).ToString("0.##") : string.Empty;

    internal static string Status(PersonSummary person, DateTimeOffset now)
    {
        if (person.JoinedAt is null)
        {
            var left = person.InviteExpiresAt is { } at
                ? DateTimeOffset.FromUnixTimeMilliseconds(at) - now
                : TimeSpan.Zero;
            return left <= TimeSpan.Zero ? "Invitation ran out"
                : left.TotalDays < 1 ? "Invited, less than a day left"
                : $"Invited, {(int)Math.Ceiling(left.TotalDays)} days left";
        }
        return person.Paused ? "Paused"
            : person.LastActiveAt is { } active ? $"Active {Ago(DateTimeOffset.FromUnixTimeMilliseconds(active), now)}"
            : "Not active yet";
    }

    internal static string Details(PersonSummary person)
    {
        if (person.JoinedAt is null)
        {
            return person.Email ?? "Has not joined yet";
        }
        var used = person.LimitBytes is { } limit
            ? $"{Bytes(person.UsedBytes)} of {Bytes(limit)}"
            : Bytes(person.UsedBytes);
        var files = person.FileCount == 1 ? "1 file" : $"{person.FileCount} files";
        var devices = person.Devices == 1 ? "1 device" : $"{person.Devices} devices";
        return $"{used} · {files} · {devices}";
    }

    public static string Ago(DateTimeOffset at, DateTimeOffset now)
    {
        var age = now - at;
        return age.TotalMinutes < 5 ? "now"
            : age.TotalHours < 1 ? $"{(int)age.TotalMinutes} minutes ago"
            : age.TotalHours < 2 ? "an hour ago"
            : age.TotalDays < 1 ? $"{(int)age.TotalHours} hours ago"
            : age.TotalDays < 2 ? "yesterday"
            : $"{(int)age.TotalDays} days ago";
    }

    public static string Uptime(ulong seconds) =>
        seconds < 3600 ? $"{seconds / 60} min"
        : seconds < 86400 ? $"{seconds / 3600} h"
        : seconds < 2 * 86400 ? "1 day"
        : $"{seconds / 86400} days";

    /// <summary>What needs the admin's attention, the worst first. Null if nothing does.</summary>
    internal static string? Warning(ServerStats stats, DateTimeOffset now)
    {
        if (stats.DiskTotalBytes > 0 && stats.DiskFreeBytes < stats.DiskTotalBytes / 20)
        {
            return $"The server's disk is almost full: {Bytes(stats.DiskFreeBytes)} left.";
        }
        if (!stats.BackupsOn)
        {
            return "The server makes no backups. If its disk breaks, everybody's files are gone.";
        }
        if (stats.LastBackupAt is not { } last || now - DateTimeOffset.FromUnixTimeMilliseconds(last) > TimeSpan.FromDays(3))
        {
            return "The last backup is more than three days old. Is the backup disk connected?";
        }
        var failed = stats.Days.TakeLast(1).Sum(day => day.FailedSignIns);
        return failed > 100 ? $"There were {failed} wrong sign-ins today. Somebody may be guessing passwords." : null;
    }

    /// <summary>The text to send to somebody by hand.</summary>
    internal static string Message(Invitation invitation, DateTimeOffset expires) =>
        $"You are invited to my private cloud drive. Open this link on your phone or PC, it opens the app or shows you where to get it:\n\n{invitation.Link}\n\nIt works once, until {expires.ToLocalTime():d MMMM}.";
}
