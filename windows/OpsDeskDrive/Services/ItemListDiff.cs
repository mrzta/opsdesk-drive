namespace OpsDeskDrive.Services;

public enum ItemListChangeKind
{
    Remove,
    Insert,
    Move,
    Replace,
}

/// <summary>One step that turns an old list into a new one. They are applied in order.</summary>
public sealed record ItemListChange<T>(
    ItemListChangeKind Kind,
    int Index,
    T? Item = default,
    int FromIndex = -1);

/// <summary>
/// Finds the changes between two versions of a list, so that a reload can update only what differs
/// instead of clearing everything. Plain and free of UI types, so it can be tested on its own.
/// The key must be unique within each list.
/// </summary>
public static class ItemListDiff
{
    public const int DefaultMaxChanges = 1000;

    /// <summary>
    /// The changes to apply to <paramref name="before"/> to get <paramref name="after"/>, in order,
    /// or null when replacing the whole list is better (too many changes, or repeated keys).
    /// An empty list means there is nothing to change.
    /// </summary>
    public static IReadOnlyList<ItemListChange<T>>? Compute<T>(
        IReadOnlyList<T> before,
        IReadOnlyList<T> after,
        Func<T, string> key,
        IEqualityComparer<T>? comparer = null,
        int maxChanges = DefaultMaxChanges)
    {
        comparer ??= EqualityComparer<T>.Default;
        if (before.Count == 0 || after.Count == 0)
        {
            return before.Count == 0 && after.Count == 0 ? [] : null;
        }

        // With repeated keys, which of them is meant would be a guess.
        var afterKeys = new HashSet<string>(StringComparer.Ordinal);
        foreach (var item in after)
        {
            if (!afterKeys.Add(key(item)))
            {
                return null;
            }
        }

        var changes = new List<ItemListChange<T>>();
        var work = new List<T>(before);

        for (var i = work.Count - 1; i >= 0; i--)
        {
            if (!afterKeys.Contains(key(work[i])))
            {
                changes.Add(new ItemListChange<T>(ItemListChangeKind.Remove, i));
                work.RemoveAt(i);
            }
        }
        if (changes.Count > maxChanges)
        {
            return null;
        }

        var position = new Dictionary<string, int>(work.Count, StringComparer.Ordinal);
        for (var i = 0; i < work.Count; i++)
        {
            if (!position.TryAdd(key(work[i]), i))
            {
                return null;
            }
        }

        // Items that keep their relative order need no move; the rest do.
        var order = new List<int>(work.Count);
        foreach (var item in after)
        {
            if (position.TryGetValue(key(item), out var at))
            {
                order.Add(at);
            }
        }
        if (order.Count - LongestIncreasingSubsequence(order) > maxChanges)
        {
            return null;
        }

        for (var i = 0; i < after.Count; i++)
        {
            var target = after[i];
            var targetKey = key(target);
            if (i >= work.Count || !string.Equals(key(work[i]), targetKey, StringComparison.Ordinal))
            {
                var from = IndexOfKey(work, key, targetKey, i + 1);
                if (from >= 0)
                {
                    changes.Add(new ItemListChange<T>(ItemListChangeKind.Move, i, FromIndex: from));
                    var moved = work[from];
                    work.RemoveAt(from);
                    work.Insert(i, moved);
                }
                else
                {
                    changes.Add(new ItemListChange<T>(ItemListChangeKind.Insert, i, target));
                    work.Insert(i, target);
                }
            }
            if (!comparer.Equals(work[i], target))
            {
                changes.Add(new ItemListChange<T>(ItemListChangeKind.Replace, i, target));
                work[i] = target;
            }
            if (changes.Count > maxChanges)
            {
                return null;
            }
        }
        return changes;
    }

    private static int IndexOfKey<T>(List<T> items, Func<T, string> key, string wanted, int start)
    {
        for (var i = start; i < items.Count; i++)
        {
            if (string.Equals(key(items[i]), wanted, StringComparison.Ordinal))
            {
                return i;
            }
        }
        return -1;
    }

    /// <summary>The length of the longest increasing subsequence, in O(n log n).</summary>
    private static int LongestIncreasingSubsequence(IReadOnlyList<int> values)
    {
        var tails = new List<int>();
        foreach (var value in values)
        {
            var at = tails.BinarySearch(value);
            if (at < 0)
            {
                at = ~at;
            }
            if (at == tails.Count)
            {
                tails.Add(value);
            }
            else
            {
                tails[at] = value;
            }
        }
        return tails.Count;
    }
}
