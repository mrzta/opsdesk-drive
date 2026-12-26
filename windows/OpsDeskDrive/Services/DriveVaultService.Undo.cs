namespace OpsDeskDrive.Services;

/// <summary>Low-level rename and move by node id, for undo.</summary>
public sealed partial class DriveVaultService
{
    public Task RenameNodeAsync(string nodeId, string newName, string? parentId)
    {
        var client = RequireClient();
        return Task.Run(() => client.RenameNode(nodeId, newName, parentId));
    }

    public Task MoveNodeAsync(string nodeId, string? parentId)
    {
        var client = RequireClient();
        return Task.Run(() => client.MoveNode(nodeId, parentId));
    }
}

/// <summary>Connects undo to the unlocked vault in this app session.</summary>
internal sealed class VaultUndoOperations : IUndoOperations
{
    private readonly DriveVaultService _vault;

    public VaultUndoOperations(DriveVaultService vault)
    {
        _vault = vault;
    }

    public async Task<IReadOnlyList<UndoNode>> ListNodesAsync()
    {
        var nodes = await _vault.ListNodesAsync();
        return nodes
            .Select(node => new UndoNode(node.NodeId, node.ParentId, node.IsDir, node.Name, node.Version))
            .ToList();
    }

    public async Task<IReadOnlyList<UndoTrashItem>> ListTrashAsync()
    {
        var items = await _vault.ListTrashAsync();
        return items
            .Select(item => new UndoTrashItem(item.NodeId, item.ParentId, item.IsDir, item.Name))
            .ToList();
    }

    public async Task<bool> RestoreFromTrashAsync(string nodeId, bool includeContents)
    {
        var result = await _vault.RestoreFromTrashAsync(nodeId, includeContents);
        return result.Incomplete.Length > 0;
    }

    public Task MoveNodeAsync(string nodeId, string? parentId) =>
        _vault.MoveNodeAsync(nodeId, parentId);

    public Task RenameNodeAsync(string nodeId, string newName, string? parentId) =>
        _vault.RenameNodeAsync(nodeId, newName, parentId);
}
