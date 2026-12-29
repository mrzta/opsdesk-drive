using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public sealed record ActivityItemViewModel(
    long SeqId,
    string Kind,
    string Name,
    bool IsDir,
    ulong SizeBytes,
    long TimestampUnix);

public sealed record ActivityPageViewModel(
    IReadOnlyList<ActivityItemViewModel> Entries,
    long? NextBeforeSeq,
    bool HasMore);

/// <summary>Activity history. Names are decrypted inside drive_ffi.dll.</summary>
public sealed partial class DriveVaultService
{
    public Task<ActivityPageViewModel> ListActivityAsync(uint limit = 50, long? beforeSeq = null)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            var page = client.ListActivity(limit, beforeSeq);
            var entries = page.Entries
                .Select(entry => new ActivityItemViewModel(
                    entry.SeqId,
                    entry.Kind,
                    entry.Name,
                    entry.IsDir,
                    entry.SizeBytes,
                    entry.Timestamp))
                .ToList();
            return new ActivityPageViewModel(entries, page.NextBeforeSeq, page.HasMore);
        });
    }
}
