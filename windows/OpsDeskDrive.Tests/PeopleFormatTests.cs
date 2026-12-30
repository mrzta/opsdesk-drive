using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class PeopleFormatTests
{
    private static readonly DateTimeOffset Now = new(2026, 12, 29, 12, 0, 0, TimeSpan.Zero);

    private static long At(double daysAgo) => Now.AddDays(-daysAgo).ToUnixTimeMilliseconds();

    private static PersonSummary Person(long? joined, long? expires = null, bool paused = false, long? active = null) =>
        new("id", "Anna", "anna@example.com", 2UL << 30, 1UL << 30, 1, 2, active, At(9), joined, expires, paused);

    [Theory]
    [InlineData("", null)]
    [InlineData("  ", null)]
    [InlineData("50", 50UL << 30)]
    [InlineData("0.5", 1UL << 29)]
    [InlineData("0,5", 1UL << 29)]
    public void ReadsLimits(string typed, ulong? expected)
    {
        Assert.True(PeopleFormat.TryParseLimit(typed, out var limit));
        Assert.Equal(expected, limit);
    }

    [Theory]
    [InlineData("0")]
    [InlineData("-5")]
    [InlineData("many")]
    [InlineData("5 GB")]
    [InlineData("99999999")]
    public void RefusesOtherLimits(string typed) => Assert.False(PeopleFormat.TryParseLimit(typed, out _));

    [Fact]
    public void SaysHowSomebodyIsDoing()
    {
        Assert.Equal("Invited, 7 days left", PeopleFormat.Status(Person(null, At(-7)), Now));
        Assert.Equal("Invited, less than a day left", PeopleFormat.Status(Person(null, At(-0.5)), Now));
        Assert.Equal("Invitation ran out", PeopleFormat.Status(Person(null, At(1)), Now));
        Assert.Equal("Paused", PeopleFormat.Status(Person(At(5), paused: true, active: At(0)), Now));
        Assert.Equal("Active yesterday", PeopleFormat.Status(Person(At(5), active: At(1.5)), Now));
        Assert.Equal("Not active yet", PeopleFormat.Status(Person(At(5)), Now));
        Assert.Equal("1 GB of 2 GB \u00b7 1 file \u00b7 2 devices", PeopleFormat.Details(Person(At(5))));
        Assert.Equal("anna@example.com", PeopleFormat.Details(Person(null)));
    }

    [Fact]
    public void WarnsAboutTheWorstFirst()
    {
        ServerStats Stats(ulong free, bool backups, long? last, long failed = 0) => new(
            "v1", 1, 0, 0, 0, 0, 0, free, 1000, null, null, null, 1, backups, last, false, true,
            [new ServerDay("2026-12-29", 1, 0, 0, failed, 0)]);
        Assert.Contains("almost full", PeopleFormat.Warning(Stats(10, false, null), Now));
        Assert.Contains("no backups", PeopleFormat.Warning(Stats(500, false, null), Now));
        Assert.Contains("three days", PeopleFormat.Warning(Stats(500, true, At(4)), Now));
        Assert.Contains("guessing", PeopleFormat.Warning(Stats(500, true, At(0.5), 500), Now));
        Assert.Null(PeopleFormat.Warning(Stats(500, true, At(0.5), 3), Now));
    }

    [Fact]
    public void SaysWhatTheServerSays()
    {
        var full = new DriveException.Server(507, "your space on this server is used up");
        Assert.Equal("Your space on this server is used up.", ErrorText.FormatError(full));
        Assert.DoesNotContain("internal", ErrorText.FormatError(new DriveException.Server(500, "internal database error")));
    }
}
