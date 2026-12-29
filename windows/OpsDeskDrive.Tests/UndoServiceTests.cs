using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class UndoServiceTests
{
    [Fact]
    public async Task RenameUndo_RestoresOldNameAndClearsAction()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "folder", false, "new.txt", 2));
        var undo = new UndoService(ops);
        undo.RecordRename(
            new UndoNode("n1", "folder", false, "old.txt", 1),
            "new.txt",
            2,
            "renamed");

        var result = await undo.UndoAsync();

        Assert.True(result.Completed);
        Assert.False(result.Refused);
        Assert.Equal(new[] { "rename:n1:old.txt:folder" }, ops.Calls);
        Assert.Null(undo.LastAction);
        Assert.Equal("Renamed \"new.txt\" back to \"old.txt\".", result.Message);
    }

    [Fact]
    public async Task RenameUndo_RefusesWhenItemChangedSince()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "folder", false, "new.txt", 3));
        var undo = new UndoService(ops);
        undo.RecordRename(
            new UndoNode("n1", "folder", false, "old.txt", 1),
            "new.txt",
            2,
            "renamed");

        var result = await undo.UndoAsync();

        Assert.False(result.Completed);
        Assert.True(result.Refused);
        Assert.Empty(ops.Calls);
        Assert.Contains("has changed since", result.Message);
    }

    [Fact]
    public async Task RenameUndo_RefusesWhenOldNameIsTaken()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "folder", false, "new.txt", 2));
        ops.Nodes.Add(new UndoNode("n2", "folder", false, "old.txt", 1));
        var undo = new UndoService(ops);
        undo.RecordRename(
            new UndoNode("n1", "folder", false, "old.txt", 1),
            "new.txt",
            2,
            "renamed");

        var result = await undo.UndoAsync();

        Assert.True(result.Refused);
        Assert.Empty(ops.Calls);
        Assert.Contains("already in that folder", result.Message);
    }

    [Fact]
    public async Task MoveUndo_MovesBackToOriginalFolder()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "other", false, "a.txt", 5));
        ops.Nodes.Add(new UndoNode("work", null, true, "Work", 1));
        ops.Nodes.Add(new UndoNode("other", null, true, "Other", 1));
        var undo = new UndoService(ops);
        undo.RecordMove(
            [new UndoMove(new UndoNode("n1", "work", false, "a.txt", 4), "other", 5)],
            "moved");

        var result = await undo.UndoAsync();

        Assert.True(result.Completed);
        Assert.Equal(new[] { "move:n1:work" }, ops.Calls);
        Assert.Equal("Moved \"a.txt\" back to \"Work\".", result.Message);
        Assert.Equal("work", ops.Nodes.Single(node => node.NodeId == "n1").ParentId);
    }

    [Fact]
    public async Task MoveUndo_UsesMyDriveForTopLevel()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "other", false, "a.txt", 5));
        ops.Nodes.Add(new UndoNode("other", null, true, "Other", 1));
        var undo = new UndoService(ops);
        undo.RecordMove(
            [new UndoMove(new UndoNode("n1", null, false, "a.txt", 4), "other", 5)],
            "moved");

        var result = await undo.UndoAsync();

        Assert.True(result.Completed);
        Assert.Equal(new[] { "move:n1:root" }, ops.Calls);
        Assert.Equal("Moved \"a.txt\" back to My Drive.", result.Message);
    }

    [Fact]
    public async Task MoveUndo_RefusesWhenOriginalFolderIsGone()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "other", false, "a.txt", 5));
        var undo = new UndoService(ops);
        undo.RecordMove(
            [new UndoMove(new UndoNode("n1", "work", false, "a.txt", 4), "other", 5)],
            "moved");

        var result = await undo.UndoAsync();

        Assert.True(result.Refused);
        Assert.Empty(ops.Calls);
        Assert.Contains("no longer there", result.Message);
    }

    [Fact]
    public async Task MoveUndo_RefusesWhenItemMovedAgain()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "third", false, "a.txt", 5));
        ops.Nodes.Add(new UndoNode("work", null, true, "Work", 1));
        var undo = new UndoService(ops);
        undo.RecordMove(
            [new UndoMove(new UndoNode("n1", "work", false, "a.txt", 4), "other", 5)],
            "moved");

        var result = await undo.UndoAsync();

        Assert.True(result.Refused);
        Assert.Empty(ops.Calls);
        Assert.Contains("has changed since", result.Message);
    }

    [Fact]
    public async Task MoveUndo_RefusesWhenOriginalFolderHasSameName()
    {
        var ops = new FakeOperations();
        ops.Nodes.Add(new UndoNode("n1", "other", false, "a.txt", 5));
        ops.Nodes.Add(new UndoNode("work", null, true, "Work", 1));
        ops.Nodes.Add(new UndoNode("n2", "work", false, "A.TXT", 1));
        var undo = new UndoService(ops);
        undo.RecordMove(
            [new UndoMove(new UndoNode("n1", "work", false, "a.txt", 4), "other", 5)],
            "moved");

        var result = await undo.UndoAsync();

        Assert.True(result.Refused);
        Assert.Empty(ops.Calls);
        Assert.Contains("already in that folder", result.Message);
    }

    [Fact]
    public async Task TrashUndo_RestoresWithContentsAndReportsIncomplete()
    {
        var ops = new FakeOperations { IncompleteRestore = true };
        ops.Trash.Add(new UndoTrashItem("n1", "folder", true, "Docs"));
        var undo = new UndoService(ops);
        undo.RecordTrash([new UndoNode("n1", "folder", true, "Docs", 1)], "trashed");

        var result = await undo.UndoAsync();

        Assert.True(result.Completed);
        Assert.Equal(new[] { "restore:n1:True" }, ops.Calls);
        Assert.Contains("some contents could not be restored", result.Message);
    }

    [Fact]
    public async Task TrashUndo_RefusesWhenItemIsNoLongerInTrash()
    {
        var ops = new FakeOperations();
        var undo = new UndoService(ops);
        undo.RecordTrash([new UndoNode("n1", "folder", false, "a.txt", 1)], "trashed");

        var result = await undo.UndoAsync();

        Assert.True(result.Refused);
        Assert.Empty(ops.Calls);
        Assert.Contains("no longer in the trash", result.Message);
    }

    [Fact]
    public async Task Undo_WithNothingRecorded_IsRefused()
    {
        var undo = new UndoService(new FakeOperations());

        var result = await undo.UndoAsync();

        Assert.True(result.Refused);
        Assert.Equal("There is nothing to undo.", result.Message);
    }

    private sealed class FakeOperations : IUndoOperations
    {
        public List<UndoNode> Nodes { get; } = [];
        public List<UndoTrashItem> Trash { get; } = [];
        public List<string> Calls { get; } = [];
        public bool IncompleteRestore { get; set; }

        public Task<IReadOnlyList<UndoNode>> ListNodesAsync() =>
            Task.FromResult<IReadOnlyList<UndoNode>>(Nodes.ToList());

        public Task<IReadOnlyList<UndoTrashItem>> ListTrashAsync() =>
            Task.FromResult<IReadOnlyList<UndoTrashItem>>(Trash.ToList());

        public Task<bool> RestoreFromTrashAsync(string nodeId, bool includeContents)
        {
            Calls.Add($"restore:{nodeId}:{includeContents}");
            Trash.RemoveAll(item => item.NodeId == nodeId);
            return Task.FromResult(IncompleteRestore);
        }

        public Task MoveNodeAsync(string nodeId, string? parentId)
        {
            Calls.Add($"move:{nodeId}:{parentId ?? "root"}");
            var index = Nodes.FindIndex(node => node.NodeId == nodeId);
            if (index >= 0)
            {
                Nodes[index] = Nodes[index] with { ParentId = parentId };
            }
            return Task.CompletedTask;
        }

        public Task RenameNodeAsync(string nodeId, string newName, string? parentId)
        {
            Calls.Add($"rename:{nodeId}:{newName}:{parentId ?? "root"}");
            var index = Nodes.FindIndex(node => node.NodeId == nodeId);
            if (index >= 0)
            {
                Nodes[index] = Nodes[index] with { Name = newName, ParentId = parentId };
            }
            return Task.CompletedTask;
        }
    }
}
