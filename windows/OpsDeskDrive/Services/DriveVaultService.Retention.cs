using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public sealed record RetentionSettingsViewModel(uint? VersionsDays, uint? TrashDays);

public sealed partial class DriveVaultService
{
    public Task<RetentionSettingsViewModel> GetRetentionAsync()
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            RetentionSettings retention = client.GetRetention();
            return new RetentionSettingsViewModel(retention.VersionsDays, retention.TrashDays);
        });
    }

    public Task<RetentionSettingsViewModel> SetRetentionAsync(uint? versionsDays, uint? trashDays)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            RetentionSettings retention = client.SetRetention(versionsDays, trashDays);
            return new RetentionSettingsViewModel(retention.VersionsDays, retention.TrashDays);
        });
    }
}
