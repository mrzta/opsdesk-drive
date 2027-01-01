namespace OpsDeskDrive.Services;

public enum ActivationAction
{
    None,
    OpenItem,
    VersionHistory,
    Join,
    SharedFolder,
}

/// <summary>
/// An item the app was asked to show when started from File Explorer's right-click menu or from
/// another launch, or the invitation of a server. Node ids are always canonical UUIDs; anything else is refused.
/// </summary>
public sealed partial record ActivationRequest(
    ActivationAction Action, string? NodeId, string? Server = null, string? Code = null, string? Name = null)
{
    private const string JoinPrefix = "opsdeskdrive://join";

    [System.Text.RegularExpressions.GeneratedRegex(
        @"\Aopsdeskdrive://join/?\?server=(?<server>[A-Za-z0-9.-]{1,253}(:|%3A)?[0-9]{0,5})(&name=(?<name>[a-z0-9._-]{1,40}))?#(?<code>([A-Z2-9]{4}-){3}[A-Z2-9]{4})\z",
        System.Text.RegularExpressions.RegexOptions.CultureInvariant)]
    private static partial System.Text.RegularExpressions.Regex Invitation();

    private const string SharedPrefix = "opsdeskdrive://shared";

    [System.Text.RegularExpressions.GeneratedRegex(
        @"\Aopsdeskdrive://shared/?\?server=(?<server>[A-Za-z0-9.-]{1,253}(:|%3A)?[0-9]{0,5})#(?<code>folder\.[0-9a-f]{32}\.[A-Za-z0-9_-]{43})\z",
        System.Text.RegularExpressions.RegexOptions.CultureInvariant)]
    private static partial System.Text.RegularExpressions.Regex FolderInvitation();

    private const string OpenPrefix = "--open-item=";
    private const string VersionsPrefix = "--version-history=";

    public static ActivationRequest None { get; } = new(ActivationAction.None, null);

    public static ActivationRequest Parse(IEnumerable<string> args)
    {
        ActivationRequest? found = null;
        foreach (var arg in args)
        {
            if (arg.StartsWith(JoinPrefix, StringComparison.OrdinalIgnoreCase))
            {
                return ParseInvitation(arg);
            }
            if (arg.StartsWith(SharedPrefix, StringComparison.OrdinalIgnoreCase))
            {
                return ParseFolderInvitation(arg);
            }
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

    private static ActivationRequest ParseInvitation(string link)
    {
        var match = Invitation().Match(link);
        return match.Success
            ? new ActivationRequest(
                ActivationAction.Join, null, match.Groups["server"].Value.Replace("%3A", ":"), match.Groups["code"].Value,
                match.Groups["name"].Success ? match.Groups["name"].Value : null)
            : None;
    }

    private static ActivationRequest ParseFolderInvitation(string link)
    {
        var match = FolderInvitation().Match(link);
        return match.Success
            ? new ActivationRequest(
                ActivationAction.SharedFolder, null, match.Groups["server"].Value.Replace("%3A", ":"), match.Groups["code"].Value)
            : None;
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
        ActivationAction.Join when Server is not null => $"{JoinPrefix}?server={Server}{(Name is null ? "" : $"&name={Name}")}#{Code}",
        ActivationAction.SharedFolder when Server is not null => $"{SharedPrefix}?server={Server}#{Code}",
        _ => null,
    };

    public static ActivationRequest ParseMessage(string? line)
    {
        if (line is null)
        {
            return None;
        }
        var text = line.TrimEnd('\r', '\n');
        if (text.StartsWith(JoinPrefix, StringComparison.Ordinal))
        {
            return ParseInvitation(text);
        }
        if (text.StartsWith(SharedPrefix, StringComparison.Ordinal))
        {
            return ParseFolderInvitation(text);
        }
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
