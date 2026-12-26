using OpsDeskDrive.Models;

namespace OpsDeskDrive.Services;

/// <summary>Stars are encrypted inside each item's metadata; the server cannot read them.</summary>
public sealed partial class DriveVaultService
{
    public Task<IReadOnlyList<DriveItemViewModel>> ListStarredAsync()
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<DriveItemViewModel>>(() =>
        {
            var nodes = client.ListStarred();
            return nodes
                .Select(n => new DriveItemViewModel(
                    n.NodeId,
                    n.ParentId,
                    n.IsDir,
                    n.Name,
                    n.Path,
                    n.SizeBytes,
                    n.MimeType,
                    n.Version,
                    n.UpdatedAt))
                .ToList();
        });
    }

    public Task SetStarredAsync(string nodeId, bool starred)
    {
        var client = RequireClient();
        return Task.Run(() => client.SetStarred(nodeId, starred));
    }

    public Task<bool> ToggleStarredAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            var next = !client.IsStarred(nodeId);
            client.SetStarred(nodeId, next);
            return next;
        });
    }
}
