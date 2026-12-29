using OpsDeskDrive.Services;
using System.Diagnostics;
using Xunit;

namespace OpsDeskDrive.Tests;

public class FolderIndexTests
{
    private readonly ITestOutputHelper _output;

    public FolderIndexTests(ITestOutputHelper output) => _output = output;

    private sealed record Item(string NodeId, string? ParentId, string Name);

    private static FolderIndex<Item> Build(params Item[] items) =>
        FolderIndex<Item>.Build(items, i => i.NodeId, i => i.ParentId);

    [Fact]
    public void ChildrenOf_ListsOnlyTheDirectChildrenInOrder()
    {
        var index = Build(
            new Item("a", null, "Photos"),
            new Item("b", "a", "One.jpg"),
            new Item("c", null, "Notes.txt"),
            new Item("d", "a", "Two.jpg"),
            new Item("e", "b", "Deep.jpg"));

        Assert.Equal(new[] { "b", "d" }, index.ChildrenOf("a").Select(i => i.NodeId));
        Assert.Equal(new[] { "a", "c" }, index.ChildrenOf(null).Select(i => i.NodeId));
        Assert.Equal(new[] { "e" }, index.ChildrenOf("b").Select(i => i.NodeId));
        Assert.Empty(index.ChildrenOf("d"));
    }

    [Fact]
    public void ChildrenOf_ShowsItemsWithAMissingFolderAtTheTop()
    {
        var index = Build(
            new Item("a", null, "Top"),
            new Item("b", "gone", "Orphan"),
            new Item("c", "a", "Child"));

        Assert.Equal(new[] { "a", "b" }, index.ChildrenOf(null).Select(i => i.NodeId));
    }

    [Fact]
    public void Find_IgnoresCaseLikeFileExplorerHandsIdsOver()
    {
        var index = Build(new Item("AbC", null, "One"));

        Assert.Equal("One", index.Find("abc")?.Name);
        Assert.Equal("One", index.Find("ABC")?.Name);
        Assert.Null(index.Find("other"));
        Assert.Null(index.Find(null));
    }

    [Fact]
    public void All_KeepsTheLoadedOrder()
    {
        var index = Build(new Item("1", null, "a"), new Item("2", null, "b"), new Item("3", null, "c"));

        Assert.Equal(new[] { "1", "2", "3" }, index.All.Select(i => i.NodeId));
    }

    [Fact]
    public void Empty_HasNothing()
    {
        Assert.Empty(FolderIndex<Item>.Empty.All);
        Assert.Empty(FolderIndex<Item>.Empty.ChildrenOf(null));
        Assert.Null(FolderIndex<Item>.Empty.Find("x"));
    }

    [Fact]
    public void Build_ArrangesFiftyThousandItemsOnce()
    {
        var items = Enumerable.Range(0, 50_000)
            .Select(i => new Item($"id{i}", i < 100 ? null : $"id{i % 100}", $"file{i}"))
            .ToArray();

        var build = Stopwatch.StartNew();
        var index = Build(items);
        build.Stop();
        _output.WriteLine($"Building the index once for 50,000 items: {build.Elapsed.TotalMilliseconds:0.##} ms");

        Assert.Equal(50_000, index.All.Count);
        var seen = index.ChildrenOf(null)
            .Concat(Enumerable.Range(0, 100).SelectMany(i => index.ChildrenOf($"id{i}")))
            .Select(i => i.NodeId)
            .ToList();
        Assert.Equal(50_000, seen.Count);
        Assert.Equal(50_000, seen.Distinct().Count());
        Assert.Equal("file1234", index.Find("id1234")?.Name);
    }

    [Fact]
    public void OpeningAFolderAmongFiftyThousandItems_DoesNotScanThemAll()
    {
        var items = Enumerable.Range(0, 50_000)
            .Select(i => new Item($"id{i}", i < 100 ? null : $"id{i % 100}", $"file{i}"))
            .ToArray();
        var byId = items.Select(i => i.NodeId).ToHashSet(StringComparer.Ordinal);
        var index = Build(items);
        const int opens = 200;

        // What every navigation did before: look at all 50,000 items.
        var scanning = Stopwatch.StartNew();
        var scanned = 0;
        for (var open = 0; open < opens; open++)
        {
            var folder = $"id{open % 100}";
            scanned += items.Count(i =>
                (i.ParentId is not null && byId.Contains(i.ParentId) ? i.ParentId : null) == folder);
        }
        scanning.Stop();

        // What it does now: one lookup in the index.
        var indexed = Stopwatch.StartNew();
        var found = 0;
        for (var open = 0; open < opens; open++)
        {
            found += index.ChildrenOf($"id{open % 100}").Count;
        }
        indexed.Stop();

        Assert.Equal(scanned, found);
        _output.WriteLine(
            $"Opening a folder among 50,000 items, {opens} times: " +
            $"scanning every item took {scanning.Elapsed.TotalMilliseconds:0.#} ms " +
            $"({scanning.Elapsed.TotalMilliseconds / opens:0.###} ms each); " +
            $"the index took {indexed.Elapsed.TotalMilliseconds:0.###} ms " +
            $"({indexed.Elapsed.TotalMicroseconds / opens:0.###} us each).");
        Assert.True(
            indexed.Elapsed < scanning.Elapsed,
            $"indexed {indexed.Elapsed.TotalMilliseconds:0.###} ms, scanning {scanning.Elapsed.TotalMilliseconds:0.###} ms");
    }
}
