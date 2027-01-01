using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class ServerConsoleTests
{
    // A Tuesday afternoon, two hours ahead of UTC, so that a mistake with time zones shows.
    private static readonly DateTimeOffset Now = new(2026, 12, 29, 14, 10, 0, TimeSpan.FromHours(2));

    private static long At(double hoursAgo) => Now.AddHours(-hoursAgo).ToUnixTimeMilliseconds();

    private static ServerHealth Empty { get; } = new(null, null, [], [], null, null, null, null, null, null, [], []);

    private static HealthCheck Check(string id, HealthState state, string? title = null) =>
        new(id, state, title ?? id, "Something about it.");

    private static ConsoleSection Section(ServerHealth health, string id, MailSettings? mail = null) =>
        ServerConsole.Sections(health, mail, Now).Single(section => section.Id == id);

    private static string? Fact(ConsoleSection section, string label) =>
        section.Groups.SelectMany(group => group.Facts).SingleOrDefault(fact => fact.Label == label)?.Value;

    [Fact]
    public void SaysInOneLineHowTheServerIs()
    {
        var well = ServerConsole.Verdict(ServerConsoleSamples.Healthy(Now));
        Assert.Equal((HealthState.Good, "Everything is well"), (well.State, well.Title));
        Assert.True(well.Reached);

        var look = ServerConsole.Verdict(ServerConsoleSamples.Copies(Now));
        Assert.Equal((HealthState.Attention, "Something needs a look"), (look.State, look.Title));
        Assert.Equal("Database needs a look.", look.Detail);

        var broken = ServerConsole.Verdict(ServerConsoleSamples.Problems(Now));
        Assert.Equal((HealthState.Trouble, "Something is not working"), (broken.State, broken.Title));
        Assert.Equal("Backup is not working. Storage, Updates, Sign-ins and Requests need a look.", broken.Detail);
    }

    [Fact]
    public void TheServerDecidesAndTheWorstCheckDoesWhenItDoesNot()
    {
        // What the server says counts, whatever its checks look like.
        var said = Empty with { State = HealthState.Good, Checks = [Check("database", HealthState.Trouble)] };
        Assert.Equal(HealthState.Good, ServerConsole.StateOf(said));

        HealthState? Of(params HealthCheck[] checks) => ServerConsole.StateOf(Empty with { Checks = checks });
        Assert.Null(Of());
        Assert.Equal(HealthState.Good, Of(Check("database", HealthState.Good), Check("mail", HealthState.Off)));
        Assert.Equal(HealthState.Attention, Of(Check("database", HealthState.Good), Check("backup", HealthState.Off)));
        Assert.Equal(HealthState.Attention, Of(Check("storage", HealthState.Attention), Check("mail", HealthState.Good)));
        Assert.Equal(HealthState.Trouble, Of(Check("storage", HealthState.Attention), Check("database", HealthState.Trouble)));

        // A server without a backup says that this is what it wants a look at.
        string Detail(params HealthCheck[] checks) =>
            ServerConsole.Verdict(Empty with { State = HealthState.Attention, Checks = checks }).Detail;
        Assert.Equal("Backup is not set up.", Detail(Check("backup", HealthState.Off), Check("mail", HealthState.Off)));
        Assert.EndsWith("needs a look. Backup is not set up.",
            Detail(Check("storage", HealthState.Attention), Check("backup", HealthState.Off)));

        // Without anything to name, the first problem says what it is.
        var unnamed = Empty with { State = HealthState.Attention, Problems = [new("new", "The moon is full.", null, null)] };
        Assert.Equal("The moon is full.", ServerConsole.Verdict(unnamed).Detail);
        var silent = ServerConsole.Verdict(Empty);
        Assert.Equal((null, "The server is running"), (silent.State, silent.Title));
    }

    [Fact]
    public void AnOlderServerIsJudgedByWhatThisAppCanSee()
    {
        var fine = ServerConsole.Verdict(ServerConsoleSamples.Stats(Now), Now);
        Assert.Equal((HealthState.Good, "No problems found"), (fine.State, fine.Title));
        var full = ServerConsole.Verdict(ServerConsoleSamples.Stats(Now, diskFree: 10, diskTotal: 1000), Now);
        Assert.Equal(HealthState.Attention, full.State);
        Assert.Contains("almost full", full.Detail);
    }

    [Fact]
    public void SaysWhenTheServerCannotBeAskedAndKeepsTheAgeOfWhatIsShown()
    {
        var offline = ServerConsole.Verdict(new DriveException.Network("down"), Now.AddMinutes(-3), Now);
        Assert.False(offline.Reached);
        Assert.Null(offline.State);
        Assert.Equal("The server cannot be reached", offline.Title);
        Assert.Equal("What you see is from 3 minutes ago. Trying again every few seconds.", offline.Detail);

        var never = ServerConsole.Verdict(new DriveException.Network("down"), null, Now);
        Assert.Equal("Check that this PC is online. Trying again every few seconds.", never.Detail);

        var broken = ServerConsole.Verdict(new DriveException.Server(500, "boom"), Now.AddSeconds(-40), Now);
        Assert.Equal("The server did not answer as it should", broken.Title);
        Assert.Contains("40 seconds ago", broken.Detail);
        Assert.DoesNotContain("boom", broken.Title + broken.Detail);

        Assert.Equal("Only the admin sees this", ServerConsole.Verdict(new DriveException.Server(403, "no"), null, Now).Title);
        Assert.Equal("Sign in again to see the server", ServerConsole.Verdict(new DriveException.Unauthorized("no"), null, Now).Title);
    }

    [Fact]
    public void ShowsEveryCheckInTheServersOrderAlsoOnesItDoesNotKnow()
    {
        var health = ServerConsoleSamples.Healthy(Now) with
        {
            Checks =
            [
                Check("moon", HealthState.Attention, "Moon"),
                Check("storage", HealthState.Good, "Storage"),
                Check("storage", HealthState.Trouble, "Storage again"),
                Check("mail", HealthState.Off, "Email"),
            ],
        };
        var sections = ServerConsole.Sections(health, null, Now);
        Assert.Equal(["moon", "storage", "mail"], sections.Select(section => section.Id));
        Assert.Equal((HealthState.Attention, "Moon", "Something about it."), (sections[0].State, sections[0].Title, sections[0].Detail));
        // Nothing more is known about a check from a newer server, or about email that is not set up.
        Assert.Empty(sections[0].Groups);
        Assert.Empty(sections[2].Groups);
        Assert.NotEmpty(sections[1].Groups);

        // A check whose part the server left out is still a line.
        var bare = Empty with { Checks = [Check("database", HealthState.Good), Check("copies", HealthState.Good)] };
        Assert.All(ServerConsole.Sections(bare, null, Now), section => Assert.Empty(section.Groups));
    }

    [Fact]
    public void OneCopyIsSimplyTheServer()
    {
        var server = Section(ServerConsoleSamples.Healthy(Now), "copies");
        var only = Assert.Single(server.Groups);
        Assert.Null(only.Title);
        Assert.Null(only.Note);
        Assert.Equal("v1.2.0", Fact(server, "Version"));
        Assert.Equal("22 days", Fact(server, "Running for"));
        Assert.Equal("9% busy", Fact(server, "Processors (4)"));
        Assert.Equal("1.5 GB of 4 GB used", Fact(server, "Memory of the machine"));
        Assert.Equal("70 MB", Fact(server, "Memory the server itself uses"));
        Assert.Equal("3", Fact(server, "Requests right now"));
        Assert.Null(Fact(server, "Last heard from"));
        // The machine is told about, but one copy has no share of anything, and is not called a copy.
        Assert.Equal("Medium, with an ordinary disk (like an SSD)", Fact(server, "Machine"));
        Assert.Equal("1.8 ms", Fact(server, "Making a small file safe takes"));
        Assert.Equal("410 MB a second", Fact(server, "The disk writes"));
        Assert.Equal("2,600 MB a second", Fact(server, "The processors work through"));
        Assert.Equal("22 days ago", Fact(server, "Machine tested"));
        Assert.Null(Fact(server, "Its share of the requests"));
        Assert.DoesNotContain(only.Facts, fact => (fact.Label + fact.Value).Contains("cop", StringComparison.OrdinalIgnoreCase));
        var memory = only.Facts.Single(fact => fact.Label == "Memory of the machine");
        Assert.Equal(0.375, memory.Fraction);
    }

    [Fact]
    public void SeveralCopiesAreNamedWithWhatEachDoes()
    {
        var server = Section(ServerConsoleSamples.Copies(Now), "copies");
        Assert.Equal(["drive-server-0", "drive-server-1", "drive-server-2"], server.Groups.Select(group => group.Title));
        Assert.Equal("Does the backups and the clean-up.", server.Groups[0].Note);
        Assert.Equal("Answered this PC just now.", server.Groups[1].Note);
        Assert.Equal(string.Empty, server.Groups[2].Note);
        Assert.All(server.Groups, group => Assert.Equal(HealthState.Good, group.State));
        Assert.Equal("Just now", server.Groups[2].Facts.Single(fact => fact.Label == "Last heard from").Value);
        // Each machine in everyday words, and the stronger one with more of the work.
        string?[] Of(string label) => server.Groups.Select(group => group.Facts.SingleOrDefault(fact => fact.Label == label)?.Value).ToArray();
        Assert.Equal(
            ["Strong, with a quick disk (like NVMe)", "Medium, with an ordinary disk (like an SSD)", "Small, with a slow disk (like a hard disk)"],
            Of("Machine"));
        Assert.Equal(["54%", "33%", "13%"], Of("Its share of the requests"));
        Assert.Equal(0.54, server.Groups[0].Facts.Single(fact => fact.Label == "Its share of the requests").Fraction);
        Assert.Equal(["0.3 ms", "1.9 ms", "14 ms"], Of("Making a small file safe takes"));

        // More work than processors is all of them busy, not more.
        var lost = ServerConsoleSamples.Copies(Now);
        lost = lost with { Copies = [lost.Copies[0] with { Load = 9, State = HealthState.Trouble, SeenAt = At(0.05) }, lost.Copies[1]] };
        var first = Section(lost, "copies").Groups[0];
        Assert.Equal(HealthState.Trouble, first.State);
        Assert.Equal(1, first.Facts.Single(fact => fact.Label == "Processors (4)").Fraction);
        var heard = first.Facts.Single(fact => fact.Label == "Last heard from");
        Assert.Equal(("3 minutes ago", true), (heard.Value, heard.Warn));
    }

    [Fact]
    public void AMachineThatIsNotTestedYetOrNotKnownLooksFineWithoutAVerdict()
    {
        Assert.Null(ServerConsole.Machine(null));
        CopyMachine Found(string? strength, string? disk) => new(strength, disk, 0.3, 850, null, null, null);
        Assert.Equal("Strong", ServerConsole.Machine(Found("strong", null)));
        Assert.Equal("Slow disk (like a hard disk)", ServerConsole.Machine(Found(null, "slow")));
        Assert.Equal("Small", ServerConsole.Machine(Found("small", "from_a_newer_server")));
        Assert.Null(ServerConsole.Machine(Found("huge", "tape")));

        var copies = ServerConsoleSamples.Copies(Now);
        copies = copies with
        {
            Copies =
            [
                copies.Copies[0] with { Machine = null, SharePercent = null },
                copies.Copies[1] with { Machine = Found("huge", "tape") },
            ],
        };
        var groups = Section(copies, "copies").Groups;
        // Not tested yet: the row is as it was before there were tests.
        Assert.DoesNotContain(groups[0].Facts, fact => fact.Label is "Machine" or "Its share of the requests" or "The disk writes");
        Assert.Contains(groups[0].Facts, fact => fact.Label == "Version");
        // A word from a newer server: no verdict, but the numbers.
        Assert.DoesNotContain(groups[1].Facts, fact => fact.Label == "Machine");
        Assert.Equal("850 MB a second", groups[1].Facts.Single(fact => fact.Label == "The disk writes").Value);
        Assert.DoesNotContain(groups[1].Facts, fact => fact.Label is "The disk reads" or "Machine tested");
    }

    [Fact]
    public void TellsAboutTheDatabaseAndItsStandbys()
    {
        var single = Section(ServerConsoleSamples.Healthy(Now), "database");
        Assert.Equal("PostgreSQL 19.0", Fact(single, "Version"));
        Assert.Equal("0.4 ms", Fact(single, "Answers in"));
        Assert.Equal("9 of 100", Fact(single, "Connections in use"));
        Assert.Equal("99.6%", Fact(single, "Answered from memory, without the disk"));
        // Not known is not shown, and never as zero.
        Assert.Null(Fact(single, "Longest question still running"));
        Assert.DoesNotContain(single.Groups, group => group.Title == "Standby databases");
        Assert.Equal("41 MB \u00b7 28,114 rows", Fact(single, "Files and folders of everybody"));

        var several = Section(ServerConsoleSamples.Copies(Now), "database");
        var standbys = several.Groups.Single(group => group.Title == "Standby databases").Facts;
        Assert.Equal(new ConsoleFact("drive-db-2", "In step"), standbys[0]);
        Assert.Equal(new ConsoleFact("drive-db-3", "Behind by 48 seconds, 38 MB", Warn: true), standbys[1]);
    }

    [Fact]
    public void TellsAboutStorageBackupUpdatesAndSignIns()
    {
        var healthy = ServerConsoleSamples.Healthy(Now);
        var storage = Section(healthy, "storage");
        Assert.Equal("A folder on the server's disk", Fact(storage, "Kept in"));
        Assert.Equal("1.46 TB of 1.95 TB free", Fact(storage, "Room"));
        Assert.Equal("24 minutes ago, 310 MB freed", Fact(storage, "Last clean-up"));
        var backup = Section(healthy, "backup");
        Assert.Equal("On, once a day", Fact(backup, "Backups"));
        Assert.Equal("5 hours ago, took 42 seconds", Fact(backup, "Last backup"));
        Assert.Equal("14 days ago", Fact(backup, "Oldest backup"));
        Assert.Equal("None", Fact(backup, "File pieces missing from it"));
        Assert.Equal("Yes", Fact(Section(healthy, "updates"), "Installs newer versions by itself"));
        Assert.Equal("7", Fact(Section(healthy, "sign_ins"), "Devices signed in"));
        Assert.Equal("Our drive <drive@example.com>", Fact(Section(healthy, "mail", ServerConsoleSamples.Mail), "Sends as"));

        var bad = ServerConsoleSamples.Problems(Now);
        Assert.Equal("Did not work", Fact(Section(bad, "storage"), "Last clean-up"));
        Assert.Equal("The backup disk is full.", Fact(Section(bad, "backup"), "What went wrong"));
        Assert.Equal("3", Fact(Section(bad, "backup"), "File pieces missing from it"));
        Assert.StartsWith("Did not work", Fact(Section(bad, "updates"), "Last update"));
        Assert.Equal("214", Fact(Section(bad, "sign_ins"), "Wrong passwords in the last 24 hours"));

        // Storage that is not a disk has no room to show.
        var s3 = Section(ServerConsoleSamples.Copies(Now), "storage");
        Assert.Equal("S3 storage", Fact(s3, "Kept in"));
        Assert.Null(Fact(s3, "Room"));
        // A part that says nothing has nothing to open.
        var nothing = Empty with { Checks = [Check("backup", HealthState.Off)], Backup = new(null, null, null, null, null, null, null, null, null, null) };
        Assert.Empty(Section(nothing, "backup").Groups);
    }

    [Fact]
    public void DrawsADayInHalfHoursWithZeroWhereNothingWasAsked()
    {
        TrafficPoint Point(double hoursAgo, ulong requests, ulong failed = 0, double? slowest = null) =>
            new(At(hoursAgo), requests, failed, slowest, 5, requests * 1024, requests * 2048);
        var traffic = new TrafficHealth(300,
        [
            Point(30, 999),
            Point(23.5, 10),
            Point(2.05, 7, slowest: 90),
            Point(2, 5, failed: 2, slowest: 1500),
            Point(0.1, 1),
            Point(0, 3),
        ]);
        var chart = ServerConsole.Day(traffic, ChartMeasure.Requests, Now);
        Assert.Equal(ServerConsole.DayBars, chart.Bars.Count);
        // 14:10 is in the bar from 14:00 to 14:30, which is the last one.
        Assert.Equal("14:00 to 14:30: 4 requests", chart.Bars[^1].Text);
        Assert.Equal(12, chart.Bars[^5].Value);
        Assert.Equal("12:00 to 12:30: 12 requests", chart.Bars[^5].Text);
        Assert.Equal("14:30 to 15:00: 10 requests", chart.Bars[0].Text);
        Assert.Equal(26, chart.Bars.Sum(bar => bar.Value));
        Assert.Equal(45, chart.Bars.Count(bar => bar.Value == 0));
        Assert.Equal("26 requests in the last 24 hours.", chart.Summary);
        Assert.Equal(("24 hours ago", "Now"), (chart.From, chart.To));

        Assert.Equal("2 requests failed in the last 24 hours.", ServerConsole.Day(traffic, ChartMeasure.Failed, Now).Summary);
        var slowest = ServerConsole.Day(traffic, ChartMeasure.Slowest, Now);
        Assert.Equal(1500, slowest.Bars[^5].Value);
        Assert.Equal("The slowest answer in the last 24 hours took 1.5 seconds.", slowest.Summary);
        Assert.Equal("26 KB uploaded in the last 24 hours.", ServerConsole.Day(traffic, ChartMeasure.Uploaded, Now).Summary);

        var quiet = ServerConsole.Day(new TrafficHealth(300, []), ChartMeasure.Failed, Now);
        Assert.Equal("No request failed in the last 24 hours.", quiet.Summary);
        Assert.All(quiet.Bars, bar => Assert.Equal(0, bar.Value));
        Assert.Equal("No requests in the last 24 hours.", ServerConsole.Day(new TrafficHealth(300, []), ChartMeasure.Slowest, Now).Summary);

        // The same bars a few seconds later: nothing creeps while the page is open.
        var later = ServerConsole.Day(traffic, ChartMeasure.Requests, Now.AddSeconds(50));
        Assert.Equal(chart.Bars.Select(bar => bar.Text), later.Bars.Select(bar => bar.Text));
    }

    [Fact]
    public void DrawsThirtyDaysWithAPlaceForDaysWhenTheServerWasOff()
    {
        var stats = ServerConsoleSamples.Stats(Now) with
        {
            Days =
            [
                new("2026-12-01", 100, 1 << 20, 2 << 20, 4, 5L << 30),
                new("2026-12-29", 50, 3 << 20, 0, 1, 6L << 30),
                new("2026-11-01", 999, 999, 999, 999, 999),
            ],
        };
        var today = new DateOnly(2026, 12, 29);
        var stored = ServerConsole.Month(stats, ChartMeasure.Stored, today);
        Assert.Equal(30, stored.Bars.Count);
        Assert.Equal(("30 Nov", "Today"), (stored.From, stored.To));
        Assert.Equal("1 December: 5 GB", stored.Bars[1].Text);
        Assert.Equal(0, stored.Bars[2].Value);
        Assert.Equal("6 GB stored today.", stored.Summary);
        Assert.Equal("150 requests in the last 30 days.", ServerConsole.Month(stats, ChartMeasure.Requests, today).Summary);
        Assert.Equal("4 MB uploaded in the last 30 days.", ServerConsole.Month(stats, ChartMeasure.Uploaded, today).Summary);
        Assert.Equal("5 wrong sign-ins in the last 30 days.", ServerConsole.Month(stats, ChartMeasure.WrongSignIns, today).Summary);
    }

    [Fact]
    public void TellsWhatHappenedAndWhen()
    {
        ConsoleEvent Of(string kind, double hoursAgo) =>
            ServerConsole.Event(new HealthEvent(At(hoursAgo), kind, "It happened", "More."), Now);
        Assert.Equal("13:10", Of("backup_made", 1).When);
        Assert.Equal("Yesterday, 22:10", Of("backup_made", 16).When);
        Assert.Equal("26 Dec, 14:10", Of("backup_made", 72).When);
        Assert.False(Of("backup_made", 1).Bad);
        Assert.True(Of("backup_failed", 1).Bad);
        Assert.True(Of("copy_lost", 1).Bad);
        Assert.True(Of("problem", 1).Bad);
        Assert.False(Of("problem_over", 1).Bad);
        // A kind from a newer server is shown, plainly.
        var unknown = Of("from_a_newer_server", 1);
        Assert.Equal(("\uE946", "It happened", "More.", false), (unknown.Glyph, unknown.Text, unknown.Detail, unknown.Bad));
        Assert.Equal("Since 12:10", ServerConsole.Since(new HealthProblem("k", "t", null, At(2)), Now));
        Assert.Equal(string.Empty, ServerConsole.Since(new HealthProblem("k", "t", null, null), Now));
    }

    [Fact]
    public void WritesNumbersAsPeopleReadThem()
    {
        Assert.Equal("just now", ServerConsole.Ago(Now.AddSeconds(-4), Now));
        // A server whose clock runs ahead.
        Assert.Equal("just now", ServerConsole.Ago(Now.AddSeconds(30), Now));
        Assert.Equal("40 seconds ago", ServerConsole.Ago(Now.AddSeconds(-40), Now));
        Assert.Equal("12 minutes ago", ServerConsole.Ago(Now.AddMinutes(-12), Now));
        Assert.Equal("an hour ago", ServerConsole.Ago(Now.AddMinutes(-70), Now));
        Assert.Equal("yesterday", ServerConsole.Ago(Now.AddHours(-30), Now));
        Assert.Equal("Less than a minute", ServerConsole.Lasting(TimeSpan.FromSeconds(20)));
        Assert.Equal("45 minutes", ServerConsole.Lasting(TimeSpan.FromMinutes(45)));
        Assert.Equal("1 hour", ServerConsole.Lasting(TimeSpan.FromMinutes(80)));
        Assert.Equal("1 day", ServerConsole.Lasting(TimeSpan.FromHours(30)));
        Assert.Equal("0.4 ms", ServerConsole.Milliseconds(0.4));
        Assert.Equal("180 ms", ServerConsole.Milliseconds(180));
        Assert.Equal("2.5 seconds", ServerConsole.Milliseconds(2500));
        Assert.Equal("less than a second", ServerConsole.Seconds(0.2));
        Assert.Equal("42 seconds", ServerConsole.Seconds(41.5));
        Assert.Equal("9 minutes", ServerConsole.Seconds(512));
        Assert.Equal("3 hours", ServerConsole.Seconds(10_800));
        Assert.Equal("35%", ServerConsole.Percent(35.2));
        Assert.Equal("99.6%", ServerConsole.Percent(99.6));
        Assert.Equal("100%", ServerConsole.Percent(100));
        Assert.Equal("1,234,567", ServerConsole.Count(1_234_567));
        // Times that no calendar has do not take the page down.
        Assert.Equal(1970, ServerConsole.Time(long.MinValue).Year);
        Assert.Equal(9999, ServerConsole.Time(long.MaxValue).Year);
    }

    [Fact]
    public void TheSamplesShowWhatTheyAreFor()
    {
        foreach (var name in new[] { "console", "console-problems", "console-copies", "console-old", "console-offline" })
        {
            var sample = ServerConsoleSamples.Named(name, Now);
            Assert.Equal(name == "console-old", sample.Health is null);
            Assert.Equal(name == "console-offline", sample.SilentFor is not null);
            if (sample.Health is { } health)
            {
                // Eight checks, and something to open behind each that is set up.
                var sections = ServerConsole.Sections(health, sample.Mail, Now);
                Assert.Equal(8, sections.Count);
                Assert.All(sections, section => Assert.Equal(section.Id != "mail" || sample.Mail is not null, section.Groups.Count > 0));
                // Email can be set up there while it is not, and nothing else.
                Assert.All(sections, section => Assert.Equal(section.Id == "mail" && sample.Mail is null, section.CanSetUp));
                Assert.Equal(ServerConsole.DayBars, ServerConsole.Day(health.Traffic!, ChartMeasure.Requests, Now).Bars.Count);
            }
        }
        Assert.Equal(3, ServerConsoleSamples.Copies(Now).Copies.Length);
        Assert.Single(ServerConsoleSamples.Healthy(Now).Copies);
        Assert.Empty(ServerConsoleSamples.Healthy(Now).Problems);
        Assert.Equal(4, ServerConsoleSamples.Problems(Now).Problems.Length);
    }
}

public class ConsolePollingTests
{
    private static readonly DateTimeOffset Now = new(2026, 12, 29, 12, 0, 0, TimeSpan.Zero);

    [Fact]
    public void AsksOnlyWhileSomebodyCanSeeThePage()
    {
        var polling = new ConsolePolling();
        Assert.False(polling.Running);
        // Signed in, but on another page.
        Assert.False(polling.Show(signedIn: true));
        Assert.False(polling.Running);
        // Opening the page asks at once.
        Assert.True(polling.Show(page: true));
        Assert.True(polling.Running);
        // Told the same again, nothing starts twice.
        Assert.False(polling.Show(page: true));

        Assert.False(polling.Show(window: false));
        Assert.False(polling.Running);
        Assert.True(polling.Show(window: true));
        Assert.False(polling.Show(page: false));
        Assert.False(polling.Running);
        Assert.True(polling.Show(page: true));
        Assert.False(polling.Show(signedIn: false));
        Assert.False(polling.Running);
    }

    [Fact]
    public void AsksForEverythingFirstAndThenOnceAMinute()
    {
        var polling = new ConsolePolling();
        polling.Show(page: true, signedIn: true);
        var asked = Enumerable.Range(0, 13).Select(_ => polling.NextIsEverything()).ToList();
        Assert.Equal([0, 6, 12], asked.Select((everything, at) => everything ? at : -1).Where(at => at >= 0));

        // After changing something, and after coming back to the page.
        polling.AskEverythingNext();
        Assert.True(polling.NextIsEverything());
        Assert.False(polling.NextIsEverything());
        polling.Show(page: false);
        polling.Show(page: true);
        Assert.True(polling.NextIsEverything());
    }

    [Fact]
    public void KeepsWhenTheServerLastAnsweredWhileItDoesNot()
    {
        var polling = new ConsolePolling();
        polling.Show(page: true, signedIn: true);
        Assert.Null(polling.LastAnswer);
        polling.Answered(Now);
        polling.Failed(new DriveException.Network("down"));
        Assert.Equal(Now, polling.LastAnswer);
        Assert.NotNull(polling.Problem);
        // It goes on trying.
        Assert.True(polling.Running);
        polling.Answered(Now.AddSeconds(10));
        Assert.Null(polling.Problem);
        Assert.Equal(Now.AddSeconds(10), polling.LastAnswer);
    }

    [Fact]
    public void StopsWhenTheSessionEndedUntilSomebodySignsInAgain()
    {
        var polling = new ConsolePolling();
        polling.Show(page: true, signedIn: true);
        polling.Answered(Now);
        polling.Failed(new DriveException.Unauthorized("expired"));
        Assert.True(polling.Stopped);
        Assert.False(polling.Running);

        // Nothing of the account before is left for the next one.
        polling.Show(signedIn: false);
        polling.Forget();
        Assert.Null(polling.LastAnswer);
        Assert.Null(polling.Problem);
        Assert.True(polling.Show(signedIn: true));
        Assert.True(polling.Running);
    }
}
