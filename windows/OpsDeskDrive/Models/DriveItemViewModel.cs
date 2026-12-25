namespace OpsDeskDrive.Models;

/// <summary>
/// UI-facing presentation model for a decrypted node returned by Rust `drive_ffi`.
/// </summary>
public sealed record DriveItemViewModel(
    string NodeId,
    string? ParentId,
    bool IsDir,
    string Name,
    string Path,
    ulong SizeBytes,
    string MimeType,
    ulong Version,
    long UpdatedAtUnix)
{
    public string KindLabel => IsDir ? "Folder" : "File";

    public string IconGlyph => IsDir ? "\uE8B7" : "\uE8A5";

    public string VersionLabel => $"v{Version}";

    public string FormattedSize => IsDir ? "—" : FormatBytes(SizeBytes);

    public string FormattedUpdatedAt =>
        DateTimeOffset.FromUnixTimeSeconds(UpdatedAtUnix)
            .ToLocalTime()
            .ToString("yyyy-MM-dd HH:mm:ss");

    private static string FormatBytes(ulong bytes)
    {
        const double KiB = 1024.0;
        const double MiB = KiB * 1024.0;
        const double GiB = MiB * 1024.0;

        return bytes switch
        {
            >= (ulong)GiB => $"{bytes / GiB:F2} GiB",
            >= (ulong)MiB => $"{bytes / MiB:F2} MiB",
            >= (ulong)KiB => $"{bytes / KiB:F1} KiB",
            _ => $"{bytes} B",
        };
    }
}

public sealed record SyncEventViewModel(
    long SeqId,
    string NodeId,
    string Action,
    long CreatedAtUnix)
{
    public string FormattedTime =>
        DateTimeOffset.FromUnixTimeSeconds(CreatedAtUnix)
            .ToLocalTime()
            .ToString("yyyy-MM-dd HH:mm:ss");

    public string SummaryLine
    {
        get
        {
            var label = Action.ToLowerInvariant() switch
            {
                "upsert" => "Updated",
                "delete" => "Deleted",
                _ => Action,
            };
            return $"{label} - {FormattedTime}";
        }
    }
}

public sealed record UploadSummaryViewModel(
    string NodeId,
    ulong Version,
    uint ChunkCount,
    uint ResumedSkippedChunks,
    ulong SizeBytes,
    string Blake3Hash);
