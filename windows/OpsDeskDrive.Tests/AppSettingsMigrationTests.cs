using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class AppSettingsMigrationTests
{
    [Fact]
    public void MigrateServerUrl_ReplacesBlankWithDefault()
    {
        Assert.Equal(
            "https://drive.example",
            AppSettingsMigration.MigrateServerUrl(" ", null, "https://drive.example"));
    }

    [Fact]
    public void MigrateServerUrl_ReplacesLegacyLocalhostWithoutSavedSession()
    {
        Assert.Equal(
            "https://drive.example",
            AppSettingsMigration.MigrateServerUrl(
                "http://127.0.0.1:8080",
                null,
                "https://drive.example"));
    }

    [Fact]
    public void MigrateServerUrl_PreservesLegacyLocalhostWithSavedSession()
    {
        Assert.Equal(
            "http://127.0.0.1:8080",
            AppSettingsMigration.MigrateServerUrl(
                "http://127.0.0.1:8080",
                "encrypted-session",
                "https://drive.example"));
    }

    [Fact]
    public void MigrateServerUrl_PreservesCustomServer()
    {
        Assert.Equal(
            "https://custom.example",
            AppSettingsMigration.MigrateServerUrl(
                "https://custom.example",
                null,
                "https://drive.example"));
    }

    [Theory]
    [InlineData(null)]
    [InlineData("")]
    [InlineData("  ")]
    public void MigrateGitHubRepo_ReplacesBlankWithDefault(string? repository)
    {
        Assert.Equal(
            "mrzta/opsdesk-drive",
            AppSettingsMigration.MigrateGitHubRepo(repository));
    }

    [Fact]
    public void MigrateGitHubRepo_PreservesCustomRepository()
    {
        Assert.Equal(
            "contoso/opsdesk",
            AppSettingsMigration.MigrateGitHubRepo("contoso/opsdesk"));
    }
}
