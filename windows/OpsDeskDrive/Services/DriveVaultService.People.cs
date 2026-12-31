using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>What only the admin of the server does.</summary>
public sealed partial class DriveVaultService
{
    internal Task<List<PersonSummary>> ListPeopleAsync() => AsAdmin(client => client.ListPeople().ToList());

    internal Task<Invitation> InvitePersonAsync(string name, string? email, ulong? limit) =>
        AsAdmin(client => client.InvitePerson(name, email, limit));

    internal Task<Invitation> InviteAgainAsync(string personId) => AsAdmin(client => client.InviteAgain(personId));

    internal Task EmailInvitationAsync(Invitation invitation, string email) =>
        AsAdmin(client => { client.EmailInvitation(invitation, email); return true; });

    public Task ChangePersonAsync(string personId, string name, string? email, ulong? limit, bool paused) =>
        AsAdmin(client => { client.ChangePerson(personId, name, email, limit, paused); return true; });

    public Task RemovePersonAsync(string serverUrl, string password, string personId)
    {
        var (session, username) = (SessionToken, SignedInEmail);
        if (session is null || username is null)
        {
            throw new InvalidOperationException("Sign in again first.");
        }
        return Task.Run(() => DriveFfiMethods.RemovePerson(serverUrl.Trim(), session, username, password, personId));
    }

    internal Task<ServerStats> GetServerStatsAsync() => AsAdmin(client => client.ServerStats());

    /// <summary>Nothing from a server from before it could tell how it is doing.</summary>
    internal Task<ServerHealth?> GetServerHealthAsync() => AsAdmin(client => client.ServerHealth());

    internal Task<MailSettings?> GetMailSettingsAsync() => AsAdmin(client => client.MailSettings());

    internal Task SaveMailSettingsAsync(MailSettings settings, string? password) =>
        AsAdmin(client => { client.SaveMailSettings(settings, password); return true; });

    public Task ForgetMailSettingsAsync() =>
        AsAdmin(client => { client.ForgetMailSettings(); return true; });

    public Task SendTestMailAsync(string email) =>
        AsAdmin(client => { client.SendTestMail(email); return true; });

    private Task<T> AsAdmin<T>(Func<DriveClient, T> ask)
    {
        var client = RequireClient();
        return Task.Run(() => ask(client));
    }
}
