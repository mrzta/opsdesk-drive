namespace OpsDeskDrive.Services;

public sealed partial class DriveVaultService
{
    public Task<bool> IsStarredAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.IsStarred(nodeId));
    }
}
