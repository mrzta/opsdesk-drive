namespace OpsDeskDrive.Services;

public static class AppSettingsMigration
{
    public static string MigrateServerUrl(
        string? serverUrl,
        string? encryptedSessionBase64,
        string defaultServerUrl)
    {
        if (string.IsNullOrWhiteSpace(serverUrl) ||
            (serverUrl == "http://127.0.0.1:8080" &&
             string.IsNullOrEmpty(encryptedSessionBase64)))
        {
            return defaultServerUrl;
        }

        return serverUrl;
    }

    public static string MigrateGitHubRepo(string? repository)
    {
        return string.IsNullOrWhiteSpace(repository)
            ? "mrzta/opsdesk-drive"
            : repository;
    }
}
