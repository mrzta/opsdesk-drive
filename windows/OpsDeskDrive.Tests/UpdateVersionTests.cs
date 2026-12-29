using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class UpdateVersionTests
{
    [Theory]
    [InlineData("0.2.0", 0, 2, 0)]
    [InlineData("v1.4.3", 1, 4, 3)]
    [InlineData("V2.10", 2, 10, 0)]
    [InlineData("1.2.3-beta.1+build.7", 1, 2, 3)]
    public void TryParseSemVer_ParsesSupportedTags(
        string tag,
        int major,
        int minor,
        int patch)
    {
        Assert.True(AutoUpdateService.TryParseSemVer(tag, out var version));
        Assert.Equal(major, version.Major);
        Assert.Equal(minor, version.Minor);
        Assert.Equal(patch, version.Build);
    }

    [Theory]
    [InlineData("")]
    [InlineData("latest")]
    [InlineData("1")]
    [InlineData("x.2")]
    [InlineData("-1.2.0")]
    public void TryParseSemVer_RejectsInvalidTags(string tag)
    {
        Assert.False(AutoUpdateService.TryParseSemVer(tag, out _));
    }

    [Theory]
    [InlineData("owner/repo", true)]
    [InlineData("some-owner/Repo_1.x", true)]
    [InlineData("owner/..", false)]
    [InlineData("owner/repo/releases", false)]
    [InlineData("owner/repo?x=1", false)]
    [InlineData("owner/repo\n", false)]
    [InlineData("../owner", false)]
    [InlineData("owner", false)]
    [InlineData(null, false)]
    public void IsValidRepo_AcceptsOnlyPlainNames(string? repo, bool valid)
    {
        Assert.Equal(valid, AutoUpdateService.IsValidRepo(repo));
    }

    [Fact]
    public void IsNewerVersion_HandlesNewerEqualAndOlderTags()
    {
        var current = new Version(1, 4, 3);

        Assert.True(AutoUpdateService.IsNewerVersion("v1.5.0", current));
        Assert.False(AutoUpdateService.IsNewerVersion("v1.4.3", current));
        Assert.False(AutoUpdateService.IsNewerVersion("v1.4.2", current));
    }
}
