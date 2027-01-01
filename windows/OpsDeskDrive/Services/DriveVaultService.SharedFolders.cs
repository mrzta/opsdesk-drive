using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>Folders that several people share. Their names and keys are opened inside drive_ffi.dll.</summary>
public sealed partial class DriveVaultService
{
    internal Task<IReadOnlyList<SharedFolder>> ListSharedFoldersAsync() =>
        WithClientAsync<IReadOnlyList<SharedFolder>>(client => client.ListSharedFolders());

    /// <returns>The id of the new folder.</returns>
    internal Task<string> CreateSharedFolderAsync(string name)
    {
        var me = NameForOthers;
        return WithClientAsync(client => client.CreateSharedFolder(name, me));
    }

    /// <summary>Makes a shared folder of one in the own drive, which then goes to the trash.</summary>
    /// <returns>The id of the new folder.</returns>
    internal Task<string> ShareExistingFolderAsync(string nodeId, TransferProgress progress)
    {
        var me = NameForOthers;
        return WithClientAsync(client => client.ShareExistingFolder(nodeId, me, progress));
    }

    /// <summary>What is in a shared folder, as if it were a drive of its own. To be disposed of.</summary>
    internal Task<DriveVaultService> OpenSharedFolderAsync(string folderId)
    {
        var (token, name) = (SessionToken, SignedInEmail);
        return WithClientAsync(client => new DriveVaultService
        {
            _client = client.OpenSharedFolder(folderId),
            _sessionToken = token,
            _signedInEmail = name,
        });
    }

    internal Task RenameSharedFolderAsync(string folderId, string name) =>
        WithClientAsync(client => client.RenameSharedFolder(folderId, name));

    internal Task DeleteSharedFolderAsync(string folderId) =>
        WithClientAsync(client => client.DeleteSharedFolder(folderId));

    internal async Task LeaveSharedFolderAsync(string folderId)
    {
        var me = (await WithClientAsync(client => client.ListFolderMembers(folderId))).Single(member => member.IsMe);
        await WithClientAsync(client => client.RemoveFolderMember(folderId, me.MemberId, false));
    }

    internal Task<OfferedFolder> LookAtFolderInvitationAsync(string code) =>
        WithClientAsync(client => client.LookAtFolderInvitation(code));

    /// <returns>The id of the folder.</returns>
    internal Task<string> AcceptFolderInvitationAsync(string code)
    {
        var me = NameForOthers;
        return WithClientAsync(client => client.AcceptFolderInvitation(code, me));
    }

    internal ISharedFolderPeople PeopleOf(string folderId) => new FolderPeople(this, folderId);

    private string NameForOthers => SignedInEmail is { Length: > 0 } name ? name : "Somebody";

    private Task<T> WithClientAsync<T>(Func<DriveClient, T> action)
    {
        var client = RequireClient();
        return Task.Run(() => action(client));
    }

    private Task WithClientAsync(Action<DriveClient> action)
    {
        var client = RequireClient();
        return Task.Run(() => action(client));
    }

    private sealed class FolderPeople(DriveVaultService vault, string folderId) : ISharedFolderPeople
    {
        public Task<IReadOnlyList<FolderMember>> MembersAsync() =>
            vault.WithClientAsync<IReadOnlyList<FolderMember>>(client => client.ListFolderMembers(folderId));

        public Task<IReadOnlyList<OpenFolderInvite>> InvitesAsync() =>
            vault.WithClientAsync<IReadOnlyList<OpenFolderInvite>>(client => client.ListFolderInvites(folderId));

        public Task<FolderInvitation> InviteAsync(FolderRole role) =>
            vault.WithClientAsync(client => client.InviteToFolder(folderId, role));

        public Task TakeBackAsync(string inviteId) =>
            vault.WithClientAsync(client => client.TakeBackFolderInvite(folderId, inviteId));

        public Task ChangeAsync(string memberId, FolderRole role) =>
            vault.WithClientAsync(client => client.ChangeFolderMember(folderId, memberId, role));

        public Task RemoveAsync(string memberId, bool endInvites) =>
            vault.WithClientAsync(client => client.RemoveFolderMember(folderId, memberId, endInvites));

        public async Task<string?> ProblemAsync() =>
            (await vault.ListSharedFoldersAsync()).FirstOrDefault(folder => folder.FolderId == folderId)?.Problem;
    }
}
