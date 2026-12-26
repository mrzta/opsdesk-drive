namespace OpsDeskDrive.Services;

public enum ActivationAction
{
    None,
    OpenItem,
    VersionHistory,
}

/// <summary>
/// An item the app was asked to show when started from File Explorer's right-click menu or from
/// another launch. Node ids are always canonical UUIDs; anything else is refused.
/// </summary>
public sealed record ActivationRequest(ActivationAction Action, string? NodeId)
{
    private const string OpenPrefix = "--open-item=";
    private const string VersionsPrefix = "--version-history=";

    public static ActivationRequest None { get; } = new(ActivationAction.None, null);

    public static ActivationRequest Parse(IEnumerable<string> args)
    {
        ActivationRequest? found = null;
        foreach (var arg in args)
        {
            ActivationAction action;
            string prefix;
            if (arg.StartsWith(OpenPrefix, StringComparison.Ordinal))
            {
                action = ActivationAction.OpenItem;
                prefix = OpenPrefix;
            }
            else if (arg.StartsWith(VersionsPrefix, StringComparison.Ordinal))
            {
                action = ActivationAction.VersionHistory;
                prefix = VersionsPrefix;
            }
            else
            {
                continue;
            }

            // Only one target is meaningful, and a malformed one must never open a wrong item.
            if (found is not null || !TryParseNodeId(arg[prefix.Length..], out var id))
            {
                return None;
            }
            found = new ActivationRequest(action, id);
        }
        return found ?? None;
    }

    public static bool TryParseNodeId(string? text, out string? id)
    {
        id = null;
        if (text is null || text.Length != 36 || !Guid.TryParseExact(text, "D", out var parsed))
        {
            return false;
        }
        // "D" is exactly 8-4-4-4-12 hex digits with hyphens: no braces, paths or extra text.
        id = parsed.ToString("D");
        return true;
    }

    /// <summary>Line sent to the copy already running, or null if this request cannot be sent.</summary>
    public string? ToMessage() => Action switch
    {
        ActivationAction.OpenItem when NodeId is not null => $"open {NodeId}",
        ActivationAction.VersionHistory when NodeId is not null => $"versions {NodeId}",
        _ => null,
    };

    public static ActivationRequest ParseMessage(string? line)
    {
        if (line is null)
        {
            return None;
        }
        var text = line.TrimEnd('\r', '\n');
        if (text.StartsWith("open ", StringComparison.Ordinal) &&
            TryParseNodeId(text["open ".Length..], out var openId))
        {
            return new ActivationRequest(ActivationAction.OpenItem, openId);
        }
        if (text.StartsWith("versions ", StringComparison.Ordinal) &&
            TryParseNodeId(text["versions ".Length..], out var versionsId))
        {
            return new ActivationRequest(ActivationAction.VersionHistory, versionsId);
        }
        return None;
    }
}
