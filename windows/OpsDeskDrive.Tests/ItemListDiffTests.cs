using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class ItemListDiffTests
{
    private sealed record Item(string Id, string Text);

    private static readonly Func<Item, string> Key = i => i.Id;

    private static Item I(string id, string? text = null) => new(id, text ?? id);

    private static List<Item> Apply(IEnumerable<Item> before, IReadOnlyList<ItemListChange<Item>> changes)
    {
        var list = before.ToList();
        foreach (var change in changes)
        {
            switch (change.Kind)
            {
                case ItemListChangeKind.Remove:
                    list.RemoveAt(change.Index);
                    break;
                case ItemListChangeKind.Insert:
                    list.Insert(change.Index, change.Item!);
                    break;
                case ItemListChangeKind.Move:
                    var moved = list[change.FromIndex];
                    list.RemoveAt(change.FromIndex);
                    list.Insert(change.Index, moved);
                    break;
                case ItemListChangeKind.Replace:
                    list[change.Index] = change.Item!;
                    break;
            }
        }
        return list;
    }

    [Fact]
    public void Compute_ReturnsNothingWhenTheListsAreTheSame()
    {
        var items = new[] { I("a"), I("b"), I("c") };

        var changes = ItemListDiff.Compute(items, items.ToList(), Key);

        Assert.NotNull(changes);
        Assert.Empty(changes!);
    }

    [Fact]
    public void Compute_ReturnsNothingForEqualCopies()
    {
        var before = new[] { I("a", "one"), I("b", "two") };
        var after = new[] { I("a", "one"), I("b", "two") };

        var changes = ItemListDiff.Compute(before, after, Key);

        Assert.NotNull(changes);
        Assert.Empty(changes!);
    }

    [Fact]
    public void Compute_InsertsOnlyTheNewItem()
    {
        var before = new[] { I("a"), I("b") };
        var after = new[] { I("a"), I("x"), I("b") };

        var change = Assert.Single(ItemListDiff.Compute(before, after, Key)!);

        Assert.Equal(ItemListChangeKind.Insert, change.Kind);
        Assert.Equal(1, change.Index);
        Assert.Equal("x", change.Item!.Id);
    }

    [Fact]
    public void Compute_RemovesOnlyTheGoneItem()
    {
        var before = new[] { I("a"), I("b"), I("c") };
        var after = new[] { I("a"), I("c") };

        var change = Assert.Single(ItemListDiff.Compute(before, after, Key)!);

        Assert.Equal(ItemListChangeKind.Remove, change.Kind);
        Assert.Equal(1, change.Index);
    }

    [Fact]
    public void Compute_MovesOnlyTheMovedItem()
    {
        var before = new[] { I("a"), I("b"), I("c") };
        var after = new[] { I("c"), I("a"), I("b") };

        var change = Assert.Single(ItemListDiff.Compute(before, after, Key)!);

        Assert.Equal(ItemListChangeKind.Move, change.Kind);
        Assert.Equal(0, change.Index);
        Assert.Equal(2, change.FromIndex);
    }

    [Fact]
    public void Compute_ReplacesOnlyTheChangedItem()
    {
        var before = new[] { I("a", "old"), I("b") };
        var after = new[] { I("a", "new"), I("b") };

        var change = Assert.Single(ItemListDiff.Compute(before, after, Key)!);

        Assert.Equal(ItemListChangeKind.Replace, change.Kind);
        Assert.Equal(0, change.Index);
        Assert.Equal("new", change.Item!.Text);
    }

    [Fact]
    public void Compute_GivesUpWhenTooMuchChanged()
    {
        var before = Enumerable.Range(0, 100).Select(i => I($"id{i}")).ToArray();
        var after = Enumerable.Range(0, 100).Select(i => I($"other{i}")).ToArray();

        Assert.Null(ItemListDiff.Compute(before, after, Key, maxChanges: 10));
    }

    [Fact]
    public void Compute_GivesUpOnRepeatedKeys()
    {
        Assert.Null(ItemListDiff.Compute(new[] { I("a"), I("a") }, new[] { I("a") }, Key));
    }

    [Fact]
    public void Compute_ReplacesEverythingWhenOneSideIsEmpty()
    {
        Assert.Null(ItemListDiff.Compute([], new[] { I("a") }, Key));
        Assert.Null(ItemListDiff.Compute(new[] { I("a") }, [], Key));
        Assert.Empty(ItemListDiff.Compute(Array.Empty<Item>(), Array.Empty<Item>(), Key)!);
    }

    [Fact]
    public void Compute_RandomLists_ApplyToTheSameResult()
    {
        var random = new Random(20261226);
        for (var round = 0; round < 300; round++)
        {
            var before = RandomList(random);
            var after = Mutate(random, before);

            var changes = ItemListDiff.Compute(before, after, Key);

            Assert.NotNull(changes);
            Assert.Equal(after, Apply(before, changes!));
        }
    }

    private static List<Item> RandomList(Random random)
    {
        var ids = Enumerable.Range(0, 40).Select(i => $"id{i}").OrderBy(_ => random.Next()).Take(random.Next(1, 41));
        return ids.Select(id => I(id)).ToList();
    }

    private static List<Item> Mutate(Random random, List<Item> before)
    {
        var after = before.ToList();
        var next = 100;
        for (var step = random.Next(0, 7); step > 0; step--)
        {
            switch (random.Next(4))
            {
                case 0:
                    after.Insert(random.Next(after.Count + 1), I($"new{next++}"));
                    break;
                case 1 when after.Count > 1:
                    after.RemoveAt(random.Next(after.Count));
                    break;
                case 2 when after.Count > 1:
                    var moved = after[random.Next(after.Count)];
                    after.Remove(moved);
                    after.Insert(random.Next(after.Count + 1), moved);
                    break;
                case 3:
                    var at = random.Next(after.Count);
                    after[at] = after[at] with { Text = $"changed{step}" };
                    break;
            }
        }
        return after;
    }
}
