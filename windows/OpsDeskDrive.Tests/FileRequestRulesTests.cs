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
    public void BuildLink_UsesFirstSixteenPublicKeyBytesAsLowerCaseHex()
    {
        var key = new byte[32];
        for (var i = 0; i < key.Length; i++)
        {
            key[i] = (byte)i;
        }
        var link = FileRequestRules.BuildLink(
            "https://drive.example/",
            "11111111-1111-4111-8111-111111111111",
            Convert.ToBase64String(key));

        Assert.Equal(
            "https://drive.example/r/11111111-1111-4111-8111-111111111111#000102030405060708090a0b0c0d0e0f",
            link);
    }

    [Fact]
    public void LinkFromManifest_ReadsThePublicKeyAndIgnoresOtherFields()
    {
        var key = new byte[32];
        Array.Fill(key, (byte)0xAB);
        var manifest =
            $"{{\"id\":\"x\",\"x25519_public_key_b64\":\"{Convert.ToBase64String(key)}\",\"remaining_files\":3}}";

        var link = FileRequestRules.LinkFromManifest("https://drive.example", "abc", manifest);

        Assert.Equal("https://drive.example/r/abc#abababababababababababababababab", link);
    }

    [Theory]
    [InlineData(null)]
    [InlineData("")]
    [InlineData("not json")]
    [InlineData("{\"other\":1}")]
    [InlineData("{\"x25519_public_key_b64\":\"%%%%\"}")]
    [InlineData("{\"x25519_public_key_b64\":\"AAAA\"}")]
    public void LinkFromManifest_ReturnsNullForBadInputs(string? manifest)
    {
        Assert.Null(FileRequestRules.LinkFromManifest("https://drive.example", "abc", manifest));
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
