using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class PresentationFormatTests
{
    [Theory]
    [InlineData(0UL, "0 B")]
    [InlineData(1023UL, "1023 B")]
    [InlineData(1024UL, "1.0 KiB")]
    [InlineData(1048576UL, "1.00 MiB")]
    [InlineData(1073741824UL, "1.00 GiB")]
    [InlineData(1536UL, "1.5 KiB")]
    public void FormatBytes_UsesHumanReadableUnits(ulong bytes, string expected)
    {
        Assert.Equal(expected, PresentationFormat.FormatBytes(bytes));
    }

    [Fact]
    public void FormatUnixDate_ReturnsStableLocalDateShape()
    {
        var formatted = PresentationFormat.FormatUnixDate(0);
        Assert.Matches(@"^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$", formatted);
    }

    [Theory]
    [InlineData(172800L, 86400L, "1")]
    [InlineData(86400L, 86400L, "Today")]
    [InlineData(0L, 86400L, "Today")]
    public void FormatDaysLeft_UsesTodayForExpiredOrCurrentDay(
        long expiresAt,
        long now,
        string expected)
    {
        Assert.Equal(expected, PresentationFormat.FormatDaysLeft(expiresAt, now));
    }

    [Fact]
    public void FormatDaysLeft_ShowsNeverForForever()
    {
        Assert.Equal("Never", PresentationFormat.FormatDaysLeft(long.MaxValue, 86400L));
    }

    [Theory]
    [InlineData(null, 0, "")]
    [InlineData(false, 0, "The server makes no backups")]
    [InlineData(true, null, "The server has not made a backup yet")]
    [InlineData(true, 0, "Server backed up just now")]
    [InlineData(true, 1, "Server backed up an hour ago")]
    [InlineData(true, 5, "Server backed up 5 hours ago")]
    [InlineData(true, 30, "Server backed up yesterday")]
    [InlineData(true, 100, "Last server backup was 4 days ago")]
    public void ServerBackup_SaysHowOldTheCopyIs(bool? on, int? hoursAgo, string expected)
    {
        var now = DateTimeOffset.UnixEpoch.AddDays(20_000);
        var last = hoursAgo is { } hours ? now.AddHours(-hours) : (DateTimeOffset?)null;
        Assert.Equal(expected, PresentationFormat.ServerBackup(on, last, now));
    }
}
