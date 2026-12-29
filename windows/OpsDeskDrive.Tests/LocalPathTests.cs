using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public sealed class LocalPathTests
{
    private const string Folder = @"C:\Users\me\OpsDesk Drive";

    [Theory]
    [InlineData("/Notes.txt", @"C:\Users\me\OpsDesk Drive\Notes.txt")]
    [InlineData("/Work/Reports/sales.csv", @"C:\Users\me\OpsDesk Drive\Work\Reports\sales.csv")]
    [InlineData("Notes.txt", @"C:\Users\me\OpsDesk Drive\Notes.txt")]
    public void FindsItemsInTheFolder(string drivePath, string expected)
    {
        Assert.Equal(expected, LocalPath.For(Folder, drivePath));
        Assert.Equal(expected, LocalPath.For(Folder + "\\", drivePath));
    }

    [Theory]
    [InlineData("/../secret.txt")]
    [InlineData("/Work/../../secret.txt")]
    [InlineData("/Work/.. /../secret.txt")]
    [InlineData("/C:/Windows/win.ini")]
    [InlineData("/")]
    [InlineData("")]
    public void NeverLeavesTheFolder(string drivePath) => Assert.Null(LocalPath.For(Folder, drivePath));
}
