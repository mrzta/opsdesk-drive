using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading.Tasks;

namespace OpsDeskDrive.Services;

public enum UndoActionKind
{
    Trash,
    Move,
    Rename,
}

/// <summary>A live item as it was just before an action, plus the version the action produced.</summary>
public sealed record UndoNode(string NodeId, string? ParentId, bool IsDir, string Name, ulong Version);

public sealed record UndoTrashItem(string NodeId, string? ParentId, bool IsDir, string Name);

public sealed record UndoMove(UndoNode Before, string? NewParentId, ulong NewVersion);

public sealed record UndoEntry(
    string NodeId,
    bool IsDir,
    string Name,
    string CurrentName,
    string? OriginalParentId,
    string? CurrentParentId,
    ulong ExpectedVersion);

public sealed record UndoAction(UndoActionKind Kind, IReadOnlyList<UndoEntry> Entries, string Summary);

/// <summary>Completed means the items are back where they were. Refused means nothing was changed.</summary>
public sealed record UndoResult(bool Completed, bool Refused, string Message);

public interface IUndoOperations
{
    Task<IReadOnlyList<UndoNode>> ListNodesAsync();
    Task<IReadOnlyList<UndoTrashItem>> ListTrashAsync();
    Task<bool> RestoreFromTrashAsync(string nodeId, bool includeContents);
    Task MoveNodeAsync(string nodeId, string? parentId);
    Task RenameNodeAsync(string nodeId, string newName, string? parentId);
}

/// <summary>
/// Remembers the last trash, move or rename and reverses it. Everything is checked against the
/// current items and trash first, so a changed item is refused instead of being overwritten.
/// </summary>
public sealed class UndoService
{
    private readonly IUndoOperations _operations;
    private UndoAction? _last;

    public UndoService(IUndoOperations operations)
    {
        _operations = operations;
    }

    public UndoAction? LastAction => _last;

    public bool CanUndo => _last is not null;

    public void Clear() => _last = null;

    public void RecordTrash(IReadOnlyList<UndoNode> items, string summary)
    {
        if (items.Count == 0)
        {
            return;
        }

        _last = new UndoAction(
            UndoActionKind.Trash,
            items.Select(item => new UndoEntry(
                item.NodeId,
                item.IsDir,
                item.Name,
                item.Name,
                item.ParentId,
                null,
                item.Version)).ToList(),
            summary);
    }

    public void RecordMove(IReadOnlyList<UndoMove> moves, string summary)
    {
        if (moves.Count == 0 || moves.All(move => string.Equals(
                move.Before.ParentId, move.NewParentId, StringComparison.OrdinalIgnoreCase)))
        {
            return;
        }

        _last = new UndoAction(
            UndoActionKind.Move,
            moves.Select(move => new UndoEntry(
                move.Before.NodeId,
                move.Before.IsDir,
                move.Before.Name,
                move.Before.Name,
                move.Before.ParentId,
                move.NewParentId,
                move.NewVersion)).ToList(),
            summary);
    }

    public void RecordRename(UndoNode before, string newName, ulong newVersion, string summary)
    {
        if (before.Name == newName)
        {
            return;
        }

        _last = new UndoAction(
            UndoActionKind.Rename,
            new[]
            {
                new UndoEntry(
                    before.NodeId,
                    before.IsDir,
                    before.Name,
                    newName,
                    before.ParentId,
                    before.ParentId,
                    newVersion),
            },
            summary);
    }

    public async Task<UndoResult> UndoAsync()
    {
        var action = _last;
        if (action is null)
        {
            return new UndoResult(false, true, "There is nothing to undo.");
        }

        var result = action.Kind switch
        {
            UndoActionKind.Trash => await UndoTrashAsync(action),
            UndoActionKind.Move => await UndoMoveAsync(action),
            UndoActionKind.Rename => await UndoRenameAsync(action),
            _ => new UndoResult(false, true, "That action cannot be undone."),
        };
        if (result.Completed && ReferenceEquals(_last, action))
        {
            _last = null;
        }
        return result;
    }

    private async Task<UndoResult> UndoTrashAsync(UndoAction action)
    {
        var trash = await _operations.ListTrashAsync();
        var byId = new Dictionary<string, UndoTrashItem>(StringComparer.OrdinalIgnoreCase);
        foreach (var item in trash)
        {
            byId[item.NodeId] = item;
        }

        foreach (var entry in action.Entries)
        {
            if (!byId.TryGetValue(entry.NodeId, out var item))
            {
                return Refuse(entry, "is no longer in the trash");
            }
            if (item.Name != entry.Name ||
                !string.Equals(item.ParentId, entry.OriginalParentId, StringComparison.OrdinalIgnoreCase))
            {
                return Refuse(entry, "has changed since");
            }
        }

        var incomplete = false;
        foreach (var entry in action.Entries)
        {
            incomplete |= await _operations.RestoreFromTrashAsync(entry.NodeId, includeContents: true);
        }

        if (action.Entries.Count == 1)
        {
            var entry = action.Entries[0];
            return new UndoResult(
                true,
                false,
                incomplete
                    ? $"Restored {Quote(entry.Name)}, but some contents could not be restored."
                    : $"Restored {Quote(entry.Name)} from the trash.");
        }

        return new UndoResult(
            true,
            false,
            incomplete
                ? $"Restored {action.Entries.Count} items, but some contents could not be restored."
                : $"Restored {action.Entries.Count} items from the trash.");
    }

    private async Task<UndoResult> UndoMoveAsync(UndoAction action)
    {
        var nodes = await _operations.ListNodesAsync();
        var byId = ToNodeMap(nodes);
        var moving = action.Entries
            .Select(entry => entry.NodeId)
            .ToHashSet(StringComparer.OrdinalIgnoreCase);

        foreach (var entry in action.Entries)
        {
            if (!byId.TryGetValue(entry.NodeId, out var node))
            {
                return Refuse(entry, "is no longer available");
            }
            if (!IsUnchanged(node, entry))
            {
                return Refuse(entry, "has changed since");
            }
            if (entry.OriginalParentId is { } parentId)
            {
                if (!byId.TryGetValue(parentId, out var parent) || !parent.IsDir)
                {
                    return new UndoResult(
                        false,
                        true,
                        $"Cannot undo because the folder {Quote(entry.Name)} was in is no longer there.");
                }
                if (entry.IsDir && IsWithin(byId, parentId, entry.NodeId))
                {
                    return new UndoResult(
                        false,
                        true,
                        $"Cannot undo because the folder {Quote(parent.Name)} is now inside {Quote(entry.Name)}.");
                }
            }
        }

        foreach (var entry in action.Entries)
        {
            if (HasNameConflict(nodes, moving, entry.OriginalParentId, entry.Name, entry.NodeId))
            {
                return new UndoResult(
                    false,
                    true,
                    $"Cannot undo because a file or folder named {Quote(entry.Name)} is already in that folder.");
            }
        }

        foreach (var entry in action.Entries)
        {
            await _operations.MoveNodeAsync(entry.NodeId, entry.OriginalParentId);
        }

        if (action.Entries.Count == 1)
        {
            var entry = action.Entries[0];
            var where = entry.OriginalParentId is not null &&
                byId.TryGetValue(entry.OriginalParentId, out var parent)
                ? $"to {Quote(parent.Name)}"
                : "to My Drive";
            return new UndoResult(true, false, $"Moved {Quote(entry.Name)} back {where}.");
        }

        return new UndoResult(true, false, $"Moved {action.Entries.Count} items back.");
    }

    private async Task<UndoResult> UndoRenameAsync(UndoAction action)
    {
        var entry = action.Entries[0];
        var nodes = await _operations.ListNodesAsync();
        var byId = ToNodeMap(nodes);
        if (!byId.TryGetValue(entry.NodeId, out var node))
        {
            return Refuse(entry, "is no longer available");
        }
        if (!IsUnchanged(node, entry))
        {
            return Refuse(entry, "has changed since");
        }

        var moving = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { entry.NodeId };
        if (HasNameConflict(nodes, moving, entry.OriginalParentId, entry.Name, entry.NodeId))
        {
            return new UndoResult(
                false,
                true,
                $"Cannot undo because a file or folder named {Quote(entry.Name)} is already in that folder.");
        }

        await _operations.RenameNodeAsync(entry.NodeId, entry.Name, entry.OriginalParentId);
        return new UndoResult(
            true,
            false,
            $"Renamed {Quote(entry.CurrentName)} back to {Quote(entry.Name)}.");
    }

    private static Dictionary<string, UndoNode> ToNodeMap(IReadOnlyList<UndoNode> nodes)
    {
        var byId = new Dictionary<string, UndoNode>(StringComparer.OrdinalIgnoreCase);
        foreach (var node in nodes)
        {
            byId[node.NodeId] = node;
        }
        return byId;
    }

    private static bool IsUnchanged(UndoNode node, UndoEntry entry) =>
        node.Version == entry.ExpectedVersion &&
        node.Name == entry.CurrentName &&
        string.Equals(node.ParentId, entry.CurrentParentId, StringComparison.OrdinalIgnoreCase);

    private static bool IsWithin(
        IReadOnlyDictionary<string, UndoNode> byId,
        string folderId,
        string ancestorId)
    {
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        string? current = folderId;
        while (current is not null && seen.Add(current))
        {
            if (string.Equals(current, ancestorId, StringComparison.OrdinalIgnoreCase))
            {
                return true;
            }
            current = byId.TryGetValue(current, out var node) ? node.ParentId : null;
        }
        return false;
    }

    private static bool HasNameConflict(
        IReadOnlyList<UndoNode> nodes,
        IReadOnlySet<string> movingIds,
        string? parentId,
        string name,
        string exceptNodeId)
    {
        var key = NameKey(name);
        foreach (var node in nodes)
        {
            if (movingIds.Contains(node.NodeId) ||
                string.Equals(node.NodeId, exceptNodeId, StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }
            if (string.Equals(node.ParentId, parentId, StringComparison.OrdinalIgnoreCase) &&
                NameKey(node.Name) == key)
            {
                return true;
            }
        }
        return false;
    }

    // Matches how the core compares names when it checks a destination.
    private static string NameKey(string name) => name.Trim().ToLowerInvariant();

    private static UndoResult Refuse(UndoEntry entry, string why) =>
        new(false, true, $"Cannot undo because {Quote(entry.Name)} {why}.");

    private static string Quote(string name) => $"\"{name}\"";
}
