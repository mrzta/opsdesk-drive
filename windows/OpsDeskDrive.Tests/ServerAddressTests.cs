using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public sealed class ServerAddressTests
{
    [Theory]
    [InlineData(null, "")]
    [InlineData("  ", "")]
    [InlineData(" drive.example ", "https://drive.example")]
    [InlineData("drive.example:8443", "https://drive.example:8443")]
    [InlineData("https://drive.example", "https://drive.example")]
    [InlineData("http://192.168.1.5:8080", "http://192.168.1.5:8080")]
    public void Complete_AddsHttpsOnlyWhenLeftOut(string? typed, string expected)
    {
        Assert.Equal(expected, ServerAddress.Complete(typed));
    }

    [Fact]
    public void WithTrust_KeepsTheCertificateForItsOwnServerOnly()
    {
        const string trusted = "https://192.168.1.20:9443#cert=Y2VydA";
        Assert.Equal("https://192.168.1.20:9443", ServerAddress.Shown(trusted));
        Assert.Equal(trusted, ServerAddress.WithTrust("192.168.1.20:9443", trusted));
        Assert.Equal(trusted, ServerAddress.WithTrust("https://192.168.1.20:9443/", trusted));
        Assert.Equal("https://192.168.1.21:9443", ServerAddress.WithTrust("192.168.1.21:9443", trusted));
        Assert.Equal("https://drive.example", ServerAddress.WithTrust("drive.example", null));
    }
}
