namespace OpsDeskDrive.Services;

/// <summary>
/// A loaded list of items, arranged by id and by folder once, so that opening a folder does not
/// scan the whole list. Plain and immutable: it is built on a worker thread and read on the UI thread.
/// </summary>
public sealed class FolderIndex<T> where T : class
{
    private readonly Dictionary<string, T> _byId;
    private readonly Dictionary<string, T[]> _children;
    private readonly T[] _top;

    private FolderIndex(
        IReadOnlyList<T> all,
        Dictionary<string, T> byId,
        Dictionary<string, T[]> children,
        T[] top)
    {
        All = all;
        _byId = byId;
        _children = children;
        _top = top;
    }

    public static FolderIndex<T> Empty { get; } = new(
        [],
        new Dictionary<string, T>(StringComparer.OrdinalIgnoreCase),
        new Dictionary<string, T[]>(StringComparer.OrdinalIgnoreCase),
        []);

    /// <summary>Every item, in the order it was loaded.</summary>
    public IReadOnlyList<T> All { get; }

    public static FolderIndex<T> Build(
        IEnumerable<T> items,
        Func<T, string> id,
        Func<T, string?> parentId)
    {
        var all = items as IReadOnlyList<T> ?? items.ToArray();
        // Ids are matched without regard to case, as File Explorer hands them over.
        var byId = new Dictionary<string, T>(all.Count, StringComparer.OrdinalIgnoreCase);
        foreach (var item in all)
        {
            byId[id(item)] = item;
        }

        var children = new Dictionary<string, List<T>>(StringComparer.OrdinalIgnoreCase);
        var top = new List<T>();
        foreach (var item in all)
        {
            // An item whose folder is missing is shown at the top, so that it can still be reached.
            if (parentId(item) is { } parent && byId.ContainsKey(parent))
            {
                if (!children.TryGetValue(parent, out var list))
                {
                    children[parent] = list = [];
                }
                list.Add(item);
            }
            else
            {
                top.Add(item);
            }
        }

        return new FolderIndex<T>(
            all,
            byId,
            children.ToDictionary(
                pair => pair.Key,
                pair => pair.Value.ToArray(),
                StringComparer.OrdinalIgnoreCase),
            top.ToArray());
    }

    /// <summary>The item with this id, or null. The id is compared without regard to case.</summary>
    public T? Find(string? id) =>
        id is not null && _byId.TryGetValue(id, out var item) ? item : null;

    /// <summary>The items directly in a folder, or at the top when it is null.</summary>
    public IReadOnlyList<T> ChildrenOf(string? folder) =>
        folder is null
            ? _top
            : _children.TryGetValue(folder, out var children) ? children : [];
}
