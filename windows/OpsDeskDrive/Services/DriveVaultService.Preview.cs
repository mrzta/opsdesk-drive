namespace OpsDeskDrive.Services;

public sealed record PreviewFileContent(
    string Name,
    ulong SizeBytes,
    string MimeType,
    long UpdatedAtUnix,
    byte[] Data);

public sealed partial class DriveVaultService
{
    /// <summary>Decrypt a file into memory for preview. Nothing is written to disk.</summary>
    public Task<PreviewFileContent> PreviewFileAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            var preview = client.PreviewFile(nodeId);
            return new PreviewFileContent(
                preview.Name,
                preview.SizeBytes,
                preview.MimeType,
                preview.UpdatedAt,
                preview.Data);
        });
    }
}
