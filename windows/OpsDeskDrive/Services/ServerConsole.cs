using System.Globalization;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>One line of a part of the server: what it is, and how much. With a bar when it is a share of something.</summary>
internal sealed record ConsoleFact(string Label, string Value, double? Fraction = null, bool Warn = false);

/// <summary>Facts that belong together, such as those of one copy of the server.</summary>
internal sealed record ConsoleGroup(string? Title, HealthState? State, string? Note, IReadOnlyList<ConsoleFact> Facts);

/// <summary>
/// One thing the server checks, with what there is to see when somebody looks closer, or whether it can be set
/// up right there.
/// </summary>
internal sealed record ConsoleSection(
    string Id, string Title, HealthState State, string Detail, IReadOnlyList<ConsoleGroup> Groups, bool CanSetUp = false);

/// <summary>The one answer at the top. Without a state when the server did not say, or could not be asked.</summary>
internal sealed record ConsoleVerdict(HealthState? State, string Title, string Detail, bool Reached = true);

internal sealed record ConsoleBar(double Value, string Text);

internal sealed record ConsoleChart(IReadOnlyList<ConsoleBar> Bars, string From, string To, string Summary);

internal sealed record ConsoleEvent(string Glyph, string Text, string? Detail, string When, bool Bad);

internal enum ChartMeasure
{
    Requests,
    Failed,
    Slowest,
    Uploaded,
    Downloaded,
    Stored,
    WrongSignIns,
}

/// <summary>
/// The words and numbers of the server's side of the People and server page. The server decides what is
/// good and what is not: nothing here judges, it only says it in a way that can be read.
/// </summary>
internal static class ServerConsole
{
    private static readonly CultureInfo Plain = CultureInfo.InvariantCulture;

    /// <summary>How many bars a day is drawn with: half an hour each.</summary>
    public const int DayBars = 48;

    private static readonly TimeSpan DayBar = TimeSpan.FromMinutes(30);

    // ---------------------------------------------------------------------------------------------
    // The answer at the top
    // ---------------------------------------------------------------------------------------------

    /// <summary>What the server said, or the worst of its checks if it did not. Null if there is nothing to go by.</summary>
    public static HealthState? StateOf(ServerHealth health)
    {
        if (health.State is { } said)
        {
            return said;
        }
        if (health.Checks.Length == 0)
        {
            return null;
        }
        // Something that is not set up is no problem, except a backup.
        var states = health.Checks.Select(check =>
            check.State != HealthState.Off ? check.State
            : check.Id == "backup" ? HealthState.Attention
            : HealthState.Good).ToList();
        return states.Contains(HealthState.Trouble) ? HealthState.Trouble
            : states.Contains(HealthState.Attention) ? HealthState.Attention
            : HealthState.Good;
    }

    public static ConsoleVerdict Verdict(ServerHealth health)
    {
        string Named(HealthState state, string one, string several)
        {
            var names = health.Checks.Where(check => check.State == state && check.Title.Length > 0)
                .Select(check => check.Title).ToList();
            return names.Count == 0 ? string.Empty : $"{List(names)} {(names.Count == 1 ? one : several)}.";
        }
        var broken = Named(HealthState.Trouble, "is not working", "are not working");
        // Without a backup, the server wants a look too.
        var unsaved = health.Checks.Any(check => check is { Id: "backup", State: HealthState.Off }) ? "Backup is not set up." : null;
        var worth = Sentences(Named(HealthState.Attention, "needs a look", "need a look"), unsaved);
        var first = health.Problems.FirstOrDefault()?.Text ?? string.Empty;
        return StateOf(health) switch
        {
            HealthState.Trouble => new(HealthState.Trouble, "Something is not working",
                Sentences(broken, worth) is { Length: > 0 } text ? text : first),
            HealthState.Attention => new(HealthState.Attention, "Something needs a look",
                worth.Length > 0 ? worth : first),
            HealthState.Good => new(HealthState.Good, "Everything is well", "Nothing needs you right now."),
            _ => new(null, "The server is running", "It did not say more about itself."),
        };
    }

    /// <summary>For a server from before it could tell about its health: what this app can see by itself.</summary>
    public static ConsoleVerdict Verdict(ServerStats stats, DateTimeOffset now) =>
        PeopleFormat.Warning(stats, now) is { } warning
            ? new(HealthState.Attention, "Something needs a look", warning)
            : new(HealthState.Good, "No problems found", "The server is running, and its disk and backup look fine.");

    /// <summary>The server did not answer. What is on the page stays, with its age.</summary>
    public static ConsoleVerdict Verdict(Exception problem, DateTimeOffset? lastAnswer, DateTimeOffset now)
    {
        var kept = lastAnswer is { } at
            ? $"What you see is from {Ago(at, now)}. Trying again every few seconds."
            : "Trying again every few seconds.";
        return problem switch
        {
            DriveException.Unauthorized =>
                new(null, "Sign in again to see the server", "This PC was signed out.", Reached: false),
            DriveException.Server { status: 401 or 403 } =>
                new(null, "Only the admin sees this", "The server did not let this account look.", Reached: false),
            DriveException.Network or System.Net.Http.HttpRequestException or TimeoutException =>
                new(null, "The server cannot be reached",
                    lastAnswer is null ? $"Check that this PC is online. {kept}" : kept, Reached: false),
            _ => new(null, "The server did not answer as it should", kept, Reached: false),
        };
    }

    // ---------------------------------------------------------------------------------------------
    // The checks, and what is behind each
    // ---------------------------------------------------------------------------------------------

    /// <summary>All checks in the server's order, each with what is known about its part.</summary>
    public static IReadOnlyList<ConsoleSection> Sections(ServerHealth health, MailSettings? mail, DateTimeOffset now)
    {
        var sections = new List<ConsoleSection>();
        foreach (var check in health.Checks)
        {
            // The same one twice would be one row on the page.
            if (sections.Any(section => section.Id == check.Id))
            {
                continue;
            }
            IReadOnlyList<ConsoleGroup> groups = check.Id switch
            {
                "copies" => Copies(health.Copies, now),
                "database" when health.Database is { } database => Database(database, now),
                "storage" when health.Storage is { } storage => One(Storage(storage, now)),
                "backup" when health.Backup is { } backup => One(Backup(backup, now)),
                "updates" when health.Updates is { } updates => One(Updates(updates)),
                "sign_ins" when health.SignIns is { } signIns => One(SignIns(signIns)),
                "requests" when health.Traffic is { } traffic => One(Requests(traffic, now)),
                "mail" when mail is not null => One(
                [
                    new("Sends as", mail.Sender),
                    new("Through", $"{mail.Host}, always encrypted"),
                    new("Warnings go to", mail.WarnTo is { Length: > 0 } to ? to : "The sender's own address"),
                ]),
                _ => Array.Empty<ConsoleGroup>(),
            };
            var canSetUp = check is { Id: "mail", State: HealthState.Off } && mail is null;
            sections.Add(new(check.Id, check.Title, check.State, check.Detail, groups, canSetUp));
        }
        return sections;
    }

    private static IReadOnlyList<ConsoleGroup> One(List<ConsoleFact> facts) =>
        facts.Count == 0 ? Array.Empty<ConsoleGroup>() : new ConsoleGroup[] { new(null, null, null, facts) };

    private static IReadOnlyList<ConsoleGroup> Copies(IReadOnlyList<ServerCopy> copies, DateTimeOffset now)
    {
        // One copy is simply the server.
        var several = copies.Count > 1;
        var groups = new List<ConsoleGroup>();
        foreach (var copy in copies)
        {
            var facts = new List<ConsoleFact>();
            Add(facts, "Version", copy.Version);
            if (copy.StartedAt is { } started)
            {
                facts.Add(new("Running for", Lasting(now - Time(started))));
            }
            if (several && copy.SeenAt is { } seen)
            {
                facts.Add(new("Last heard from", Sentence(Ago(Time(seen), now)), Warn: copy.State == HealthState.Trouble));
            }
            Add(facts, "Machine", Machine(copy.Machine));
            if (several && copy.SharePercent is { } share)
            {
                // The stronger machines get more by themselves.
                facts.Add(new("Its share of the requests", Percent(share), Math.Min(1, share / 100)));
            }
            if (copy.Load is { } load && copy.Processors is > 0 and var processors)
            {
                var busy = Math.Min(1, load / processors);
                facts.Add(new(processors == 1 ? "Processor" : $"Processors ({processors})", $"{Percent(100 * busy)} busy", busy));
            }
            if (copy.MemoryTotalBytes is > 0 and var total && copy.MemoryFreeBytes is { } free)
            {
                var used = total - Math.Min(free, total);
                facts.Add(new("Memory of the machine", $"{Bytes(used)} of {Bytes(total)} used", (double)used / total));
            }
            Add(facts, "Memory the server itself uses", copy.OwnMemoryBytes, Bytes);
            Add(facts, "Requests right now", copy.RequestsNow, Count);
            Add(facts, "Devices waiting for changes", copy.DevicesWaiting, Count);
            Add(facts, "Connections to the database", copy.DatabaseConnections, Count);
            if (copy.Machine is { } machine)
            {
                // What the test found, for whoever looks closer.
                Add(facts, "Making a small file safe takes", machine.DiskSyncMs, Milliseconds);
                Add(facts, "The disk writes", machine.DiskWriteMbS, Speed);
                Add(facts, "The disk reads", machine.DiskReadMbS, Speed);
                Add(facts, "The processors work through", machine.ProcessorMbS, Speed);
                if (machine.TestedAt is { } tested)
                {
                    facts.Add(new("Machine tested", Sentence(Ago(Time(tested), now))));
                }
            }
            if (!several)
            {
                groups.Add(new(null, null, null, facts));
                continue;
            }
            string?[] notes =
            [
                copy.AnsweredThis ? "Answered this PC just now." : null,
                copy.OnDuty ? "Does the backups and the clean-up." : null,
            ];
            groups.Add(new(copy.Name ?? "A copy without a name", copy.State, Sentences(notes), facts));
        }
        return groups.Where(group => group.Facts.Count > 0 || group.Title is not null).ToList();
    }

    /// <summary>
    /// What kind of machine a copy runs on, in everyday words. Nothing before it was tested, and
    /// nothing for a word of the server that this app does not know: the numbers are still shown.
    /// </summary>
    public static string? Machine(CopyMachine? machine)
    {
        var strength = machine?.Strength switch
        {
            "strong" => "Strong",
            "medium" => "Medium",
            "small" => "Small",
            _ => null,
        };
        var disk = machine?.Disk switch
        {
            "fast" => "quick disk (like NVMe)",
            "medium" => "ordinary disk (like an SSD)",
            "slow" => "slow disk (like a hard disk)",
            _ => null,
        };
        return strength is null ? disk is null ? null : Sentence(disk)
            : disk is null ? strength
            : $"{strength}, with {(disk[0] == 'o' ? "an" : "a")} {disk}";
    }

    private static IReadOnlyList<ConsoleGroup> Database(DatabaseHealth database, DateTimeOffset now)
    {
        var facts = new List<ConsoleFact>();
        Add(facts, "Version", database.Version is { } version ? $"PostgreSQL {version}" : null);
        if (database.StartedAt is { } started)
        {
            facts.Add(new("Running for", Lasting(now - Time(started))));
        }
        Add(facts, "Size", database.SizeBytes, Bytes);
        Add(facts, "Answers in", database.AnswerMs, Milliseconds);
        if (database.Connections is { } connections)
        {
            facts.Add(database.ConnectionsMax is > 0 and var most
                ? new("Connections in use", $"{Count(connections)} of {Count(most)}", Math.Min(1, (double)connections / most))
                : new("Connections in use", Count(connections)));
        }
        Add(facts, "Answered from memory, without the disk", database.FromMemoryPercent, Percent);
        Add(facts, "Longest question still running", database.LongestQuerySeconds, Seconds);

        var groups = new List<ConsoleGroup>();
        if (facts.Count > 0)
        {
            groups.Add(new(null, null, null, facts));
        }
        if (database.Standbys.Length > 0)
        {
            groups.Add(new("Standby databases", null, "Each follows the main one, to take over if it breaks.",
                database.Standbys.Select(standby =>
                {
                    var behind = Join(
                        ", ",
                        standby.BehindSeconds is > 0 and var seconds ? Seconds(seconds) : null,
                        standby.BehindBytes is > 0 and var bytes ? Bytes(bytes) : null);
                    return standby.InStep switch
                    {
                        true => new ConsoleFact(standby.Name, "In step"),
                        false => new ConsoleFact(standby.Name, behind.Length > 0 ? $"Behind by {behind}" : "Behind", Warn: true),
                        null => new ConsoleFact(standby.Name, behind.Length > 0 ? $"Behind by {behind}" : "Not known"),
                    };
                }).ToList()));
        }
        if (database.Tables.Length > 0)
        {
            groups.Add(new("What takes the room", null, "Lists and details only. They are sealed like the files, and nothing in them can be read here.",
                database.Tables.Select(table => new ConsoleFact(table.Name, Join(
                    " \u00b7 ",
                    table.SizeBytes is { } size ? Bytes(size) : null,
                    table.Rows is { } rows ? $"{Count(rows)} {(rows == 1 ? "row" : "rows")}" : null))).ToList()));
        }
        return groups;
    }

    private static List<ConsoleFact> Storage(StorageHealth storage, DateTimeOffset now)
    {
        var facts = new List<ConsoleFact>();
        Add(facts, "Kept in", storage.Kind switch
        {
            null => null,
            "folder" => "A folder on the server's disk",
            "s3" => "S3 storage",
            var other => other,
        });
        if (storage.TotalBytes is > 0 and var total && storage.FreeBytes is { } free)
        {
            facts.Add(new("Room", $"{Bytes(free)} of {Bytes(total)} free", (double)(total - Math.Min(free, total)) / total));
        }
        else
        {
            Add(facts, "Room", storage.FreeBytes, bytes => $"{Bytes(bytes)} free");
        }
        Add(facts, "Everybody's files together", storage.UsedBytes, Bytes);
        Add(facts, "Writing a piece takes", storage.WriteMs, Milliseconds);
        if (storage.CleaningFailed == true)
        {
            facts.Add(new("Last clean-up", "Did not work", Warn: true));
        }
        else if (storage.CleanedAt is { } cleaned)
        {
            var freed = storage.CleanedBytes is > 0 and var bytes ? $", {Bytes(bytes)} freed" : string.Empty;
            facts.Add(new("Last clean-up", $"{Sentence(Ago(Time(cleaned), now))}{freed}"));
        }
        return facts;
    }

    private static List<ConsoleFact> Backup(BackupHealth backup, DateTimeOffset now)
    {
        var facts = new List<ConsoleFact>();
        Add(facts, "Backups", backup switch
        {
            { On: false } => "Off",
            { Running: true } => "One is being made now",
            { On: true } => "On, once a day",
            _ => null,
        });
        if (backup.LastAt is { } last)
        {
            var took = backup.LastSeconds is { } seconds ? $", took {Seconds(seconds)}" : string.Empty;
            facts.Add(new("Last backup", $"{Sentence(Ago(Time(last), now))}{took}"));
        }
        else if (backup.On == true)
        {
            facts.Add(new("Last backup", "None yet"));
        }
        Add(facts, "Days it can go back to", backup.CopiesKept, Count);
        if (backup.OldestAt is { } oldest)
        {
            facts.Add(new("Oldest backup", Sentence(Ago(Time(oldest), now))));
        }
        if (backup.MissingPieces is { } missing)
        {
            facts.Add(missing == 0
                ? new("File pieces missing from it", "None")
                : new("File pieces missing from it", Count(missing), Warn: true));
        }
        if (backup.TotalBytes is > 0 and var total && backup.FreeBytes is { } free)
        {
            facts.Add(new("Room on the backup disk", $"{Bytes(free)} of {Bytes(total)} free",
                (double)(total - Math.Min(free, total)) / total));
        }
        if (backup.LastError is { } error)
        {
            facts.Add(new("What went wrong", error, Warn: true));
        }
        return facts;
    }

    private static List<ConsoleFact> Updates(UpdatesHealth updates)
    {
        var facts = new List<ConsoleFact>();
        Add(facts, "Version", updates.Version);
        Add(facts, "Installs newer versions by itself", updates.ByItself, yes => yes ? "Yes" : "No");
        if (updates.Failed == true)
        {
            facts.Add(new("Last update", "Did not work. The server went on with the version before.", Warn: true));
        }
        return facts;
    }

    private static List<ConsoleFact> SignIns(SignInsHealth signIns)
    {
        var facts = new List<ConsoleFact>();
        Add(facts, "Devices signed in", signIns.Devices, Count);
        Add(facts, "Wrong passwords in the last 24 hours", signIns.WrongLastDay, Count);
        Add(facts, "Places made to wait after too many tries", signIns.WaitingAddresses, Count);
        return facts;
    }

    private static List<ConsoleFact> Requests(TrafficHealth traffic, DateTimeOffset now)
    {
        var day = traffic.Points.Where(point => now - Time(point.At) <= TimeSpan.FromDays(1)).ToList();
        var hour = day.Where(point => now - Time(point.At) <= TimeSpan.FromHours(1)).ToList();
        var facts = new List<ConsoleFact>
        {
            new("In the last hour", Count(Sum(hour, point => point.Requests))),
            new("Failed in the last hour", Count(Sum(hour, point => point.Failed))),
            new("In the last 24 hours", Count(Sum(day, point => point.Requests))),
            new("Failed in the last 24 hours", Count(Sum(day, point => point.Failed))),
        };
        var asked = Sum(day, point => point.AverageMs is null ? 0 : point.Requests);
        if (asked > 0)
        {
            var usual = day.Sum(point => (point.AverageMs ?? 0) * point.Requests) / asked;
            facts.Add(new("An answer usually takes", Milliseconds(usual)));
        }
        if (day.Max(point => point.SlowestMs) is { } slowest)
        {
            facts.Add(new("The slowest answer took", Milliseconds(slowest)));
        }
        return facts;
    }

    // ---------------------------------------------------------------------------------------------
    // Charts
    // ---------------------------------------------------------------------------------------------

    public static string Name(ChartMeasure measure) => measure switch
    {
        ChartMeasure.Requests => "Requests",
        ChartMeasure.Failed => "Failed requests",
        ChartMeasure.Slowest => "Slowest answer",
        ChartMeasure.Uploaded => "Uploaded",
        ChartMeasure.Downloaded => "Downloaded",
        ChartMeasure.Stored => "Stored in total",
        _ => "Wrong sign-ins",
    };

    public static ChartMeasure[] DayMeasures { get; } =
        [ChartMeasure.Requests, ChartMeasure.Failed, ChartMeasure.Slowest, ChartMeasure.Uploaded, ChartMeasure.Downloaded];

    public static ChartMeasure[] MonthMeasures { get; } =
        [ChartMeasure.Stored, ChartMeasure.Requests, ChartMeasure.Uploaded, ChartMeasure.Downloaded, ChartMeasure.WrongSignIns];

    private static string Amount(ChartMeasure measure, double value) => measure switch
    {
        ChartMeasure.Requests => value == 1 ? "1 request" : $"{Count(value)} requests",
        ChartMeasure.Failed => value == 0 ? "none failed" : $"{Count(value)} failed",
        ChartMeasure.Slowest => value == 0 ? "no requests" : Milliseconds(value),
        ChartMeasure.WrongSignIns => value == 1 ? "1 wrong sign-in" : $"{Count(value)} wrong sign-ins",
        _ => Bytes((ulong)Math.Max(0, value)),
    };

    /// <summary>
    /// The last 24 hours in bars of half an hour, the oldest first. The bars stand on the clock's half
    /// hours, so that they do not creep along while the page is open. Time without requests is zero.
    /// </summary>
    public static ConsoleChart Day(TrafficHealth traffic, ChartMeasure measure, DateTimeOffset now)
    {
        var end = new DateTimeOffset(now.Ticks - (now.Ticks % DayBar.Ticks) + DayBar.Ticks, now.Offset);
        var start = end - (DayBars * DayBar);
        var values = new double[DayBars];
        foreach (var point in traffic.Points)
        {
            var at = (int)Math.Floor((Time(point.At) - start) / DayBar);
            if (at < 0 || at >= DayBars)
            {
                continue;
            }
            values[at] = measure switch
            {
                ChartMeasure.Failed => values[at] + point.Failed,
                ChartMeasure.Slowest => Math.Max(values[at], point.SlowestMs ?? 0),
                ChartMeasure.Uploaded => values[at] + point.UploadedBytes,
                ChartMeasure.Downloaded => values[at] + point.DownloadedBytes,
                _ => values[at] + point.Requests,
            };
        }
        var bars = values.Select((value, at) =>
        {
            var from = start + (at * DayBar);
            return new ConsoleBar(value, $"{Clock(from)} to {Clock(from + DayBar)}: {Amount(measure, value)}");
        }).ToList();
        var summary = measure switch
        {
            ChartMeasure.Slowest => values.Max() == 0
                ? "No requests in the last 24 hours."
                : $"The slowest answer in the last 24 hours took {Milliseconds(values.Max())}.",
            ChartMeasure.Failed => values.Sum() == 0
                ? "No request failed in the last 24 hours."
                : $"{Count(values.Sum())} {(values.Sum() == 1 ? "request" : "requests")} failed in the last 24 hours.",
            ChartMeasure.Uploaded or ChartMeasure.Downloaded =>
                $"{Amount(measure, values.Sum())} {Name(measure).ToLowerInvariant()} in the last 24 hours.",
            _ => $"{Sentence(Amount(measure, values.Sum()))} in the last 24 hours.",
        };
        return new(bars, "24 hours ago", "Now", summary);
    }

    /// <summary>The last 30 days, a bar each, the oldest first. Days when the server was off have a place too.</summary>
    public static ConsoleChart Month(ServerStats stats, ChartMeasure measure, DateOnly today)
    {
        double Value(ServerDay day) => measure switch
        {
            ChartMeasure.Requests => day.Requests,
            ChartMeasure.Uploaded => day.UploadedBytes,
            ChartMeasure.Downloaded => day.DownloadedBytes,
            ChartMeasure.WrongSignIns => day.FailedSignIns,
            _ => day.UsedBytes ?? 0,
        };
        var known = new Dictionary<string, ServerDay>();
        foreach (var day in stats.Days)
        {
            known[day.Day] = day;
        }
        var days = Enumerable.Range(0, 30).Select(back => today.AddDays(back - 29)).ToList();
        var values = days.Select(day =>
            known.TryGetValue(day.ToString("yyyy-MM-dd", Plain), out var found) ? Math.Max(0, Value(found)) : 0).ToList();
        var bars = days.Select((day, at) =>
            new ConsoleBar(values[at], $"{day.ToString("d MMMM", Plain)}: {Amount(measure, values[at])}")).ToList();
        var summary = measure switch
        {
            ChartMeasure.Stored => $"{Amount(measure, values[^1])} stored today.",
            ChartMeasure.Uploaded or ChartMeasure.Downloaded =>
                $"{Amount(measure, values.Sum())} {Name(measure).ToLowerInvariant()} in the last 30 days.",
            _ => $"{Sentence(Amount(measure, values.Sum()))} in the last 30 days.",
        };
        return new(bars, days[0].ToString("d MMM", Plain), "Today", summary);
    }

    // ---------------------------------------------------------------------------------------------
    // What happened
    // ---------------------------------------------------------------------------------------------

    public static ConsoleEvent Event(HealthEvent happened, DateTimeOffset now)
    {
        var (glyph, bad) = happened.Kind switch
        {
            "started" => ("\uE768", false),
            "stopped" => ("\uE71A", false),
            "updated" => ("\uE896", false),
            "copy_lost" => ("\uE7BA", true),
            "duty_moved" => ("\uE8AB", false),
            "backup_made" => ("\uE8F7", false),
            "backup_failed" => ("\uE7BA", true),
            "cleaned_up" => ("\uEA99", false),
            "problem" => ("\uE7BA", true),
            "problem_over" => ("\uE73E", false),
            _ => ("\uE946", false),
        };
        return new(glyph, happened.Text, happened.Detail, When(Time(happened.At), now), bad);
    }

    /// <summary>The time of today, or the day with it.</summary>
    public static string When(DateTimeOffset at, DateTimeOffset now)
    {
        var (local, today) = (at.ToOffset(now.Offset), now.Date);
        return local.Date == today ? Clock(local)
            : local.Date == today.AddDays(-1) ? $"Yesterday, {Clock(local)}"
            : $"{local.ToString("d MMM", Plain)}, {Clock(local)}";
    }

    public static string Since(HealthProblem problem, DateTimeOffset now) =>
        problem.Since is { } since ? $"Since {When(Time(since), now).Replace("Yesterday", "yesterday")}" : string.Empty;

    // ---------------------------------------------------------------------------------------------
    // Numbers
    // ---------------------------------------------------------------------------------------------

    public static DateTimeOffset Time(long milliseconds) =>
        // A time that no calendar has must not take the page down.
        DateTimeOffset.FromUnixTimeMilliseconds(Math.Clamp(milliseconds, 0, 253_402_300_799_000));

    /// <summary>Like <see cref="PeopleFormat.Ago"/>, and to the second for what has only just happened.</summary>
    public static string Ago(DateTimeOffset at, DateTimeOffset now)
    {
        var age = now - at;
        return age.TotalSeconds < 15 ? "just now"
            : age.TotalSeconds < 90 ? $"{(int)age.TotalSeconds} seconds ago"
            : age.TotalMinutes < 60 ? $"{(int)age.TotalMinutes} minutes ago"
            : PeopleFormat.Ago(at, now);
    }

    public static string Lasting(TimeSpan time) =>
        time.TotalMinutes < 1 ? "Less than a minute"
        : time.TotalMinutes < 2 ? "1 minute"
        : time.TotalHours < 1 ? $"{(int)time.TotalMinutes} minutes"
        : time.TotalHours < 2 ? "1 hour"
        : time.TotalDays < 1 ? $"{(int)time.TotalHours} hours"
        : time.TotalDays < 2 ? "1 day"
        : $"{(int)time.TotalDays} days";

    public static string Milliseconds(double milliseconds) =>
        milliseconds < 10 ? $"{milliseconds.ToString("0.#", Plain)} ms"
        : milliseconds < 1000 ? $"{milliseconds.ToString("0", Plain)} ms"
        : Seconds(milliseconds / 1000);

    public static string Seconds(double seconds) =>
        seconds < 1 ? "less than a second"
        : seconds < 10 ? $"{seconds.ToString("0.#", Plain)} seconds"
        : seconds < 120 ? $"{seconds.ToString("0", Plain)} seconds"
        : seconds < 7200 ? $"{(seconds / 60).ToString("0", Plain)} minutes"
        : $"{(seconds / 3600).ToString("0", Plain)} hours";

    public static string Speed(double megabytesASecond) =>
        megabytesASecond < 10 ? $"{megabytesASecond.ToString("0.#", Plain)} MB a second" : $"{Count(megabytesASecond)} MB a second";

    public static string Percent(double percent) =>
        percent is > 99 and < 100 ? $"{percent.ToString("0.#", Plain)}%" : $"{percent.ToString("0", Plain)}%";

    public static string Count(ulong count) => count.ToString("#,0", Plain);

    private static string Count(double count) => count.ToString("#,0", Plain);

    private static string Bytes(ulong bytes) => PresentationFormat.FormatBytes(bytes);

    private static string Clock(DateTimeOffset time) => time.ToString("HH:mm", Plain);

    private static ulong Sum(IEnumerable<TrafficPoint> points, Func<TrafficPoint, ulong> value) =>
        points.Aggregate(0UL, (sum, point) => sum + Math.Min(value(point), ulong.MaxValue - sum));

    private static string Sentence(string text) => text.Length == 0 ? text : char.ToUpperInvariant(text[0]) + text[1..];

    private static string Sentences(params string?[] parts) => Join(" ", parts);

    private static string Join(string between, params string?[] parts) =>
        string.Join(between, parts.Where(part => !string.IsNullOrEmpty(part)));

    /// <summary>Such as "Storage, Backup and Email".</summary>
    private static string List(IReadOnlyList<string> names) =>
        names.Count == 1 ? names[0] : $"{string.Join(", ", names.SkipLast(1))} and {names[^1]}";

    private static void Add(List<ConsoleFact> facts, string label, string? value)
    {
        if (!string.IsNullOrEmpty(value))
        {
            facts.Add(new(label, value));
        }
    }

    private static void Add<T>(List<ConsoleFact> facts, string label, T? value, Func<T, string> text)
        where T : struct
    {
        if (value is { } known)
        {
            facts.Add(new(label, text(known)));
        }
    }
}

/// <summary>
/// When the page asks the server again. It asks while somebody can see it, and not otherwise; how the
/// server is doing every time, and the people, the 30 days and the email settings now and then.
/// </summary>
internal sealed class ConsolePolling
{
    public static readonly TimeSpan Every = TimeSpan.FromSeconds(10);

    /// <summary>Every minute.</summary>
    private const int EverythingEvery = 6;

    private int _asked;

    public bool PageShown { get; private set; }

    /// <summary>Until told otherwise: a window that was just opened is there to be seen.</summary>
    public bool WindowShown { get; private set; } = true;

    public bool SignedIn { get; private set; }

    /// <summary>After the session ended there is nothing to ask for until somebody signs in again.</summary>
    public bool Stopped { get; private set; }

    public bool Running => PageShown && WindowShown && SignedIn && !Stopped;

    /// <summary>When the server last answered.</summary>
    public DateTimeOffset? LastAnswer { get; private set; }

    /// <summary>Why it did not answer the last time. Null while it does.</summary>
    public Exception? Problem { get; private set; }

    /// <summary>True if this made the page start asking, so that it asks at once and not in ten seconds.</summary>
    public bool Show(bool? page = null, bool? window = null, bool? signedIn = null)
    {
        var before = Running;
        PageShown = page ?? PageShown;
        WindowShown = window ?? WindowShown;
        if (signedIn is { } now)
        {
            SignedIn = now;
            Stopped &= now;
        }
        if (Running && !before)
        {
            // Whatever changed while nobody looked.
            _asked = 0;
            return true;
        }
        return false;
    }

    /// <summary>Whether this time is one for everything, and not only for how the server is doing.</summary>
    public bool NextIsEverything() => _asked++ % EverythingEvery == 0;

    /// <summary>The next time is one for everything, as after changing something.</summary>
    public void AskEverythingNext() => _asked = 0;

    public void Answered(DateTimeOffset now) => (LastAnswer, Problem) = (now, null);

    public void Failed(Exception problem)
    {
        Problem = problem;
        Stopped |= problem is DriveException.Unauthorized;
    }

    /// <summary>For another account or server: nothing of the one before counts.</summary>
    public void Forget()
    {
        (LastAnswer, Problem, Stopped, _asked) = (null, null, false, 0);
    }
}
