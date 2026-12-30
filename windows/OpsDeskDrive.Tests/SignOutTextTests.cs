using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class SignOutTextTests
{
    [Fact]
    public void NamesWhatWouldBeLost()
    {
        var (title, text) = SignOutText.Warning(new(true, 1, ["Plan.txt"]));
        Assert.Equal("1 file is not in your drive yet", title);
        Assert.StartsWith("Plan.txt\n", text);
        Assert.Contains("deletes it for good", text);

        (title, text) = SignOutText.Warning(new(true, 1200, ["a", "b", "c", "d", "e"]));
        Assert.Equal($"{1200:N0} files are not in your drive yet", title);
        Assert.StartsWith($"a, b, c, d, e and {1195:N0} more\n", text);
    }

    [Fact]
    public void SaysWhenNobodyCanTell() =>
        Assert.Contains("last copies", SignOutText.Warning(new(false, 0, [])).Text);

    [Fact]
    public void SaysWhatIsLeft()
    {
        Assert.EndsWith(": Work\\a.txt", SignOutText.Left(new(["Work\\a.txt"], 0)));
        Assert.EndsWith("5 and 1 more", SignOutText.Left(new(["1", "2", "3", "4", "5", "6"], 0)));
        Assert.StartsWith("Something of your drive is still in the Recycle Bin", SignOutText.Left(new([], 3)));
        Assert.Contains("a.txt\n\nSomething", SignOutText.Left(new(["a.txt"], 1)));
        Assert.True(new LeftOnThisPc([], 0).IsNothing);
    }
}
