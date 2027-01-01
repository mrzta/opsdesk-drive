using System.Text.RegularExpressions;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>What is said about shared folders, and their invitation links.</summary>
internal static partial class SharedFolders
{
    [GeneratedRegex(
        @"\Ahttps?://(?<server>[A-Za-z0-9.-]{1,253}(:[0-9]{1,5})?)/shared/?#(?<code>folder\.[0-9a-f]{32}\.[A-Za-z0-9_-]{43})\z",
        RegexOptions.CultureInvariant)]
    private static partial Regex Link();

    /// <summary>The server and the code of an invitation link, or null if it is none.</summary>
    public static (string Server, string Code)? Read(string? link)
    {
        var match = Link().Match((link ?? string.Empty).Trim());
        return match.Success ? (match.Groups["server"].Value, match.Groups["code"].Value) : null;
    }

    /// <summary>Whether an invitation is for the server that this PC is signed in to.</summary>
    public static bool IsFor(string server, string serverUrl) =>
        Uri.TryCreate(serverUrl, UriKind.Absolute, out var uri) &&
        Uri.TryCreate($"{uri.Scheme}://{server}", UriKind.Absolute, out var other) &&
        string.Equals(uri.Authority, other.Authority, StringComparison.OrdinalIgnoreCase);

    /// <summary>Before somebody makes a shared folder of one that is in their drive.</summary>
    public static string WhatSharingDoes(string name) =>
        $"\"{name}\" moves to Shared folders with everything in it. There you invite others on this server.\n\n" +
        "It leaves My Drive and Photos, and the synced folder on your computers. Links to anything in it stop working.\n\n" +
        "The old folder goes to the trash with the earlier versions of its files. Until you empty the trash, the files " +
        "use your space twice.";


    public static bool MayChange(FolderRole role) => role is FolderRole.Editor or FolderRole.Owner;

    public static string Describe(SharedFolder folder) => string.Join(
        " · ",
        folder.Role switch
        {
            FolderRole.Owner => "Yours",
            FolderRole.Editor => "You can add and change files",
            _ => "You can look and download",
        },
        folder.Members == 1 ? "only you" : $"{folder.Members:N0} people",
        PresentationFormat.FormatBytes(folder.UsedBytes));

    public static string RoleName(FolderRole role) => role switch
    {
        FolderRole.Owner => "Owner",
        FolderRole.Editor => "Can change",
        _ => "Can look",
    };

    public static string NameOf(SharedFolder folder) => folder.Name ?? "A folder that cannot be opened";

    public static string NameOf(FolderMember member) => (member.Name ?? "Somebody") + (member.IsMe ? " (you)" : string.Empty);

    public static string DescribeInvite(OpenFolderInvite invite) =>
        $"{RoleName(invite.Role)} · works until {DateTimeOffset.FromUnixTimeMilliseconds(invite.ExpiresAt).ToLocalTime():d MMMM}";
}

/// <summary>Who is in a shared folder, and who may come in.</summary>
internal interface ISharedFolderPeople
{
    Task<IReadOnlyList<FolderMember>> MembersAsync();

    Task<IReadOnlyList<OpenFolderInvite>> InvitesAsync();

    Task<FolderInvitation> InviteAsync(FolderRole role);

    Task TakeBackAsync(string inviteId);

    Task ChangeAsync(string memberId, FolderRole role);

    /// <param name="endInvites">Whether all links that nobody has used yet stop working too.</param>
    Task RemoveAsync(string memberId, bool endInvites);

    /// <summary>What the owner should know about the folder, if anything. Makes a new key first if somebody left.</summary>
    Task<string?> ProblemAsync();
}
