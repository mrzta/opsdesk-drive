using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class FileRequestRulesTests
{
    [Fact]
    public void CheckLimits_ConvertsMegabytesAndFiles()
    {
        Assert.Null(FileRequestRules.CheckLimits(100, 20, out var maxBytes, out var maxFiles));
        Assert.Equal((ulong)(100 * 1024 * 1024), maxBytes);
        Assert.Equal(20u, maxFiles);
    }

    [Theory]
    [InlineData(0.0, 10.0)]
    [InlineData(-1.0, 10.0)]
    [InlineData(double.NaN, 10.0)]
    [InlineData(1_048_577.0, 10.0)]
    [InlineData(10.0, 0.0)]
    [InlineData(10.0, 10_001.0)]
    [InlineData(10.0, 2.5)]
    public void CheckLimits_RejectsOutOfRangeValues(double sizeMb, double files)
    {
        Assert.NotNull(FileRequestRules.CheckLimits(sizeMb, files, out _, out _));
    }

    [Fact]
    public void CheckEndDate_AcceptsTodayAndFutureAndRejectsPast()
    {
        var now = new DateTimeOffset(DateTime.Today.AddHours(12));
        Assert.Null(FileRequestRules.CheckEndDate(new DateTimeOffset(now.Date), now));
        Assert.Null(FileRequestRules.CheckEndDate(now.AddDays(2), now));
        Assert.NotNull(FileRequestRules.CheckEndDate(now.AddDays(-2), now));
    }
}
