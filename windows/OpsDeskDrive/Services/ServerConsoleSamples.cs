using System.Globalization;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>
/// Made-up servers for the pictures of the app and for its tests, so that each kind of day on a server
/// can be looked at without one: `--sample=console`, `console-problems`, `console-copies`,
/// `console-old` and `console-offline`.
/// </summary>
internal static class ServerConsoleSamples
{
    private const ulong Mb = 1UL << 20;
    private const ulong Gb = 1UL << 30;

    public sealed record Sample(
        ServerHealth? Health,
        ServerStats Stats,
        MailSettings? Mail,
        IReadOnlyList<PersonSummary> People,
        // How long ago the server answered last, if it does not any more.
        TimeSpan? SilentFor = null);

    public static Sample Named(string name, DateTimeOffset now) => name switch
    {
        "console-problems" => new(Problems(now), Stats(now, diskFree: 4 * Gb, diskTotal: 80 * Gb, backup: 4), null, People(now)),
        "console-copies" => new(Copies(now), Stats(now), Mail, People(now)),
        "console-old" => new(null, Stats(now), Mail, People(now)),
        "console-offline" => new(Healthy(now), Stats(now), Mail, People(now), TimeSpan.FromMinutes(3)),
        _ => new(Healthy(now), Stats(now), Mail, People(now)),
    };

    public static MailSettings Mail { get; } =
        new("smtp.example.com", 465, "tls", "drive", "Our drive <drive@example.com>", true, null);

    public static PersonSummary[] People(DateTimeOffset now)
    {
        long At(double daysAgo) => now.AddDays(-daysAgo).ToUnixTimeMilliseconds();
        PersonSummary Person(string name, string? email, ulong? limit, ulong used, ulong files, double active, bool paused = false) =>
            new(name, name, email, limit, used, files, 2, At(active), At(90), At(80), null, paused);
        return
        [
            Person("Anna", "anna@example.com", 200 * Gb, 48 * Gb, 9210, 0.02),
            Person("Grandpa Joe", null, null, 12 * Gb, 3104, 1.2),
            Person("Ben", "ben@example.com", 100 * Gb, 91 * Gb, 15022, 6, paused: true),
            new("4", "Mia", "mia@example.com", 50 * Gb, 0, 0, 0, null, At(1), null, At(-6), false),
        ];
    }

    public static ServerStats Stats(
        DateTimeOffset now, ulong diskFree = 1500 * Gb, ulong diskTotal = 2000 * Gb, double? backup = 5.0 / 24)
    {
        var today = DateOnly.FromDateTime(now.UtcDateTime);
        var days = Enumerable.Range(0, 30).Select(i => new ServerDay(
            today.AddDays(i - 29).ToString("yyyy-MM-dd", CultureInfo.InvariantCulture),
            900 + (i * 13 % 170), (long)((i * 7 % 11) + 1) << 28, (long)((i * 5 % 13) + 2) << 28, i % 9 == 4 ? 3 : 0,
            (long)(180 + (i * 3)) << 30)).ToArray();
        return new ServerStats("v1.2.0", 1_912_000, 3, 1, 116 * Gb, 267 * Gb, 90_000_000, diskFree, diskTotal,
            1_200_000_000, 2_000_000_000, 0.12, 1, backup is not null,
            backup is { } ago ? now.AddDays(-ago).ToUnixTimeMilliseconds() : null, true, true, days);
    }

    /// <summary>A day as a household has it: quiet at night, busy in the evening.</summary>
    private static TrafficHealth Traffic(DateTimeOffset now, int failedAround = -1)
    {
        var points = new List<TrafficPoint>();
        var newest = now.ToUnixTimeMilliseconds() / 300_000 * 300_000;
        for (var back = 287; back >= 0; back--)
        {
            var at = newest - (back * 300_000L);
            var hour = DateTimeOffset.FromUnixTimeMilliseconds(at).ToOffset(now.Offset).Hour;
            var busy = hour is >= 18 and < 23 ? 9 : hour is >= 7 and < 18 ? 4 : 0;
            var requests = (ulong)((busy * 14) + (back * 7 % 13 * busy) + (back % 11 == 0 ? 6 : 0));
            if (requests == 0)
            {
                // The server leaves out the time when nobody asked.
                continue;
            }
            var failed = failedAround >= 0 && Math.Abs(back - failedAround) < 4 ? requests / 3 : 0;
            points.Add(new TrafficPoint(at, requests, failed, 40 + (back * 37 % 190) + (failed > 0 ? 4000 : 0),
                4 + (back % 5), (ulong)(back * 5 % 9) * 6 * Mb * (ulong)busy, (ulong)(back * 3 % 7) * 11 * Mb * (ulong)busy));
        }
        return new TrafficHealth(300, [.. points]);
    }

    private static ServerCopy Copy(
        DateTimeOffset now, string name, bool answered, bool onDuty, HealthState state = HealthState.Good,
        double seenSecondsAgo = 4, double load = 0.35, string version = "v1.2.0", double? share = null,
        CopyMachine? machine = null) => new(
            Id: name, Name: name, State: state, Version: version,
            StartedAt: now.AddDays(-22).AddHours(-3).ToUnixTimeMilliseconds(),
            SeenAt: now.AddSeconds(-seenSecondsAgo).ToUnixTimeMilliseconds(),
            AnsweredThis: answered, OnDuty: onDuty, Processors: 4, Load: load,
            MemoryFreeBytes: 5 * Gb / 2, MemoryTotalBytes: 4 * Gb, OwnMemoryBytes: 70 * Mb,
            RequestsNow: answered ? 3UL : 1UL, DevicesWaiting: answered ? 5UL : 3UL, DatabaseConnections: 4,
            SharePercent: share, Machine: machine);

    /// <summary>What the test of a machine found. Rented machines differ a lot.</summary>
    private static CopyMachine Machine(
        DateTimeOffset now, string strength, string disk, double sync, double write, double read, double processor) =>
        new(strength, disk, sync, write, read, processor, now.AddDays(-22).AddHours(-3).AddSeconds(4).ToUnixTimeMilliseconds());

    private static DatabaseHealth Database(DateTimeOffset now, params DatabaseStandby[] standbys) => new(
        Version: "19.0", StartedAt: now.AddDays(-22).AddHours(-3).ToUnixTimeMilliseconds(), SizeBytes: 86 * Mb,
        AnswerMs: 0.4, Connections: 9, ConnectionsMax: 100, FromMemoryPercent: 99.6, LongestQuerySeconds: null,
        Tables:
        [
            new("Files and folders of everybody", 41 * Mb, 28_114),
            new("File pieces", 22 * Mb, 96_530),
            new("What changed, for syncing", 9 * Mb, 31_207),
            new("Photo details", 6 * Mb, 12_480),
            new("Devices and sign-ins", 1 * Mb, 23),
        ],
        Standbys: standbys);

    private static HealthEvent Event(DateTimeOffset now, double hoursAgo, string kind, string text, string? detail = null) =>
        new(now.AddHours(-hoursAgo).ToUnixTimeMilliseconds(), kind, text, detail);

    public static ServerHealth Healthy(DateTimeOffset now)
    {
        long At(double hoursAgo) => now.AddHours(-hoursAgo).ToUnixTimeMilliseconds();
        return new ServerHealth(
            CheckedAt: now.ToUnixTimeMilliseconds(),
            State: HealthState.Good,
            Checks:
            [
                new("copies", HealthState.Good, "Server", "Running for 22 days."),
                new("database", HealthState.Good, "Database", "Answers in 0.4 ms."),
                new("storage", HealthState.Good, "Storage", "1.46 TB of 1.95 TB are free."),
                new("backup", HealthState.Good, "Backup", "The last one was made 5 hours ago."),
                new("updates", HealthState.Good, "Updates", "v1.2.0 installs newer versions by itself."),
                new("sign_ins", HealthState.Good, "Sign-ins", "3 wrong passwords in the last 24 hours."),
                new("requests", HealthState.Good, "Requests", "None failed in the last hour."),
                new("mail", HealthState.Good, "Email", "Warnings go out by email."),
            ],
            Copies: [Copy(now, "drive-server", answered: true, onDuty: true, machine: Machine(now, "medium", "medium", 1.8, 410, 520, 2600))],
            Database: Database(now),
            Storage: new("folder", 1500 * Gb, 2000 * Gb, 267 * Gb, 2.1, At(0.4), 310 * Mb, false),
            Backup: new(true, false, At(5), 41.5, 14, At(14 * 24), 0, 1024 * Gb, 2048 * Gb, null),
            Updates: new("v1.2.0", true, false),
            SignIns: new(7, 3, 0),
            Traffic: Traffic(now),
            Problems: [],
            Events:
            [
                Event(now, 0.4, "cleaned_up", "Cleaned up", "310 MB of deleted files were freed."),
                Event(now, 5, "backup_made", "Backup made", "120 new file pieces."),
                Event(now, 29, "backup_made", "Backup made", "64 new file pieces."),
                Event(now, 46, "updated", "Updated to v1.2.0", "From v1.1.5."),
                Event(now, 46.01, "started", "Server started"),
                Event(now, 46.02, "stopped", "Server stopped", "For an update."),
                Event(now, 53, "backup_made", "Backup made", "310 new file pieces."),
                Event(now, 77, "backup_made", "Backup made", "12 new file pieces."),
            ]);
    }

    public static ServerHealth Problems(DateTimeOffset now)
    {
        long At(double hoursAgo) => now.AddHours(-hoursAgo).ToUnixTimeMilliseconds();
        return Healthy(now) with
        {
            State = HealthState.Trouble,
            Checks =
            [
                new("copies", HealthState.Good, "Server", "Running for 22 days."),
                new("database", HealthState.Good, "Database", "Answers in 0.9 ms."),
                new("storage", HealthState.Attention, "Storage", "4.0 GB of 80.0 GB are free."),
                new("backup", HealthState.Trouble, "Backup", "The last one did not work. The newest is 4 days old."),
                new("updates", HealthState.Attention, "Updates", "The last update did not work. v1.1.5 is still running."),
                new("sign_ins", HealthState.Attention, "Sign-ins", "214 wrong passwords in the last 24 hours. Somebody may be guessing."),
                new("requests", HealthState.Attention, "Requests", "38 failed in the last hour."),
                new("mail", HealthState.Off, "Email", "Not set up. Warnings show only in the apps."),
            ],
            Storage = new("folder", 4 * Gb, 80 * Gb, 71 * Gb, 38.0, At(26), 0, true),
            Backup = new(true, false, At(4 * 24), 512, 6, At(10 * 24), 3, 2 * Gb, 500 * Gb,
                "The backup disk is full."),
            Updates = new("v1.1.5", true, true),
            SignIns = new(7, 214, 2),
            Traffic = Traffic(now, failedAround: 5),
            Problems =
            [
                new("backup_failed", "The last backup of the server did not work.", "The backup disk is full.", At(3 * 24)),
                new("disk_full", "The server's disk is nearly full.", "4.0 GB of 80.0 GB are free.", At(9)),
                new("update_failed", "The server could not update itself.", "It went on with v1.1.5.", At(6)),
                new("sign_ins", "Many wrong passwords.", "214 in the last 24 hours. Somebody may be guessing.", At(2)),
            ],
            Events =
            [
                Event(now, 0.3, "problem", "Requests are failing", "38 in the last hour."),
                Event(now, 2, "problem", "Many wrong passwords"),
                Event(now, 6, "problem", "The update did not work", "The server went on with v1.1.5."),
                Event(now, 6.01, "started", "Server started"),
                Event(now, 9, "problem", "The disk is nearly full", "4.0 GB of 80.0 GB are free."),
                Event(now, 26, "problem", "The clean-up did not work"),
                Event(now, 72, "backup_failed", "Backup failed", "The backup disk is full."),
                Event(now, 96, "backup_made", "Backup made", "88 new file pieces."),
            ],
        };
    }

    /// <summary>Three copies on Kubernetes, with a second database that has fallen behind.</summary>
    public static ServerHealth Copies(DateTimeOffset now) => Healthy(now) with
    {
        State = HealthState.Attention,
        Checks =
        [
            new("copies", HealthState.Good, "Server", "All 3 copies are running."),
            new("database", HealthState.Attention, "Database", "A standby is 48 seconds behind."),
            new("storage", HealthState.Good, "Storage", "S3 storage answers in 18 ms."),
            new("backup", HealthState.Good, "Backup", "The last one was made 5 hours ago."),
            new("updates", HealthState.Good, "Updates", "All copies run v1.2.0."),
            new("sign_ins", HealthState.Good, "Sign-ins", "3 wrong passwords in the last 24 hours."),
            new("requests", HealthState.Good, "Requests", "None failed in the last hour."),
            new("mail", HealthState.Good, "Email", "Warnings go out by email."),
        ],
        Copies =
        [
            // One strong machine, one in the middle, and a small one with a hard disk.
            Copy(now, "drive-server-0", answered: false, onDuty: true, load: 0.9, share: 54,
                machine: Machine(now, "strong", "fast", 0.3, 850, 2100, 5200)),
            Copy(now, "drive-server-1", answered: true, onDuty: false, seenSecondsAgo: 1, load: 1.6, share: 33,
                machine: Machine(now, "medium", "medium", 1.9, 390, 510, 2400)),
            Copy(now, "drive-server-2", answered: false, onDuty: false, seenSecondsAgo: 7, load: 0.2, share: 13,
                machine: Machine(now, "small", "slow", 14, 95, 120, 900)),
        ],
        Database = Database(now,
            new DatabaseStandby("drive-db-2", true, 0, 0.0),
            new DatabaseStandby("drive-db-3", false, 38 * Mb, 48)),
        Storage = new("s3", null, null, 267 * Gb, 18.0, now.AddMinutes(-24).ToUnixTimeMilliseconds(), 310 * Mb, false),
        Updates = new("v1.2.0", false, false),
        Problems =
        [
            new("standby_behind", "A standby database has fallen behind.", "drive-db-3 is 48 seconds behind.",
                now.AddMinutes(-12).ToUnixTimeMilliseconds()),
        ],
        Events =
        [
            Event(now, 0.2, "problem", "A standby database has fallen behind", "drive-db-3."),
            Event(now, 0.4, "cleaned_up", "Cleaned up", "310 MB of deleted files were freed."),
            Event(now, 3, "duty_moved", "Backups and clean-up moved", "drive-server-0 does them now."),
            Event(now, 3.01, "copy_lost", "A copy stopped answering", "drive-server-1 came back after a minute."),
            Event(now, 5, "backup_made", "Backup made", "120 new file pieces."),
            Event(now, 46, "updated", "Updated to v1.2.0", "From v1.1.5."),
        ],
    };
}
