using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class PresentationFormatTests
{
    [Theory]
    [InlineData(0UL, "0 bytes")]
    [InlineData(1UL, "1 byte")]
    [InlineData(1023UL, "1023 bytes")]
    [InlineData(1536UL, "2 KB")]
    [InlineData(1048576UL, "1 MB")]
    [InlineData(3400000UL, "3.2 MB")]
    [InlineData(1073741824UL, "1 GB")]
    [InlineData(1649267441664UL, "1.5 TB")]
    public void FormatBytes_UsesTheUnitsOfFileExplorer(ulong bytes, string expected)
    {
        Assert.Equal(expected, PresentationFormat.FormatBytes(bytes));
    }

    [Fact]
    public void FormatUnixDate_HasTheDayAndTheClock()
    {
        var at = new DateTimeOffset(new DateTime(2027, 1, 6, 14, 30, 0, DateTimeKind.Local));
        Assert.Equal($"6 Jan 2027, {at:t}", PresentationFormat.FormatUnixDate(at.ToUnixTimeSeconds()));
    }

    [Fact]
    public void DayTitle_NamesTheLastTwoDays()
    {
        var today = new DateTime(2027, 1, 1);
        Assert.Equal("Today", PresentationFormat.DayTitle(today, today));
        Assert.Equal("Yesterday", PresentationFormat.DayTitle(new DateTime(2026, 12, 31), today));
        Assert.Equal($"{new DateTime(2026, 12, 30):D}", PresentationFormat.DayTitle(new DateTime(2026, 12, 30), today));
    }

    [Theory]
    [InlineData("/Plan.txt", "My Drive")]
    [InlineData("/Work/Taxes 2026/Bill.pdf", "My Drive / Work / Taxes 2026")]
    [InlineData("Camera/a.jpg", "My Drive / Camera")]
    public void FolderOf_SaysWhereSomethingIs(string path, string expected) =>
        Assert.Equal(expected, PresentationFormat.FolderOf(path));

    [Theory]
    [InlineData(29 * 86400L + 5, "30 days left")]
    [InlineData(86400L, "1 day left")]
    [InlineData(3600L, "1 day left")]
    [InlineData(-5L, "0 days left")]
    public void FormatDaysLeft_CountsADayThatHasBegun(long left, string expected) =>
        Assert.Equal(expected, PresentationFormat.FormatDaysLeft(1_000_000 + left, 1_000_000));

    [Fact]
    public void FormatDaysLeft_NamesWhatIsNeverDeletedByItself() =>
        Assert.Equal("Kept until you delete it", PresentationFormat.FormatDaysLeft(long.MaxValue, 86400L));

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
