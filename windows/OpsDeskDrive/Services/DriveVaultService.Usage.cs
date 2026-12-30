using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public sealed record StorageUsageViewModel(
    ulong UsedBytes,
    ulong ReclaimableBytes,
    ulong FileCount,
    ulong FolderCount,
    ulong FreeBytes,
    bool? BackupsOn,
    DateTimeOffset? LastBackup,
    bool IsAdmin,
    ulong? LimitBytes,
    IReadOnlyList<string> Warnings);

public sealed partial class DriveVaultService
{
    public Task<StorageUsageViewModel> GetUsageAsync()
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            UsageSummary usage = client.GetUsage();
            return new StorageUsageViewModel(
                usage.UsedBytes,
                usage.ReclaimableBytes,
                usage.FileCount,
                usage.FolderCount,
                usage.FreeBytes,
                usage.BackupsOn,
                usage.LastBackupAt is { } at ? DateTimeOffset.FromUnixTimeMilliseconds(at) : null,
                usage.IsAdmin == true,
                usage.LimitBytes,
                usage.Warnings);
        });
    }
}
