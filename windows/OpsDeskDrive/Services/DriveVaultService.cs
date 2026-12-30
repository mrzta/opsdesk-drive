using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;

namespace OpsDeskDrive.Services;

public sealed record AuthStatusViewModel(bool HasUsers, bool HasKeystore, bool NeedsAdminLogin);
public sealed record ServerUrlCheck(bool IsValid, string? Host, string? ErrorMessage);

public sealed record SignedInResult(string SessionToken, string Email, string KekBase64, string CipherSuite);
public sealed record TwoStepSignInResult(
    SignedInResult? Session,
    bool TwoStepRequired,
    string? ChallengeToken,
    long? ChallengeExpiresAt);
public sealed record TwoStepStatusViewModel(bool Enabled, bool SetupPending, uint BackupCodesRemaining);
public sealed record TwoStepSetupViewModel(string SecretBase32, string OtpauthUri, long ExpiresAt);
public sealed record RecoveryOutcomeViewModel(
    SignedInResult Session,
    bool TwoStepDisabled,
    string Notice);
public sealed record FileVersionViewModel(ulong Version, ulong SizeBytes, long ReplacedAtUnix);

public sealed record ShareResultViewModel(string ShareId, string Url, long? ExpiresAt);

/// <summary>A link without <c>Url</c> was made before the apps kept links: it works, but cannot be shown again.</summary>
public sealed record SharedLinkViewModel(
    string ShareId,
    string NodeId,
    long Created,
    long? Expires,
    string? Url = null,
    bool HasPassword = false,
    bool CanChangeEnd = false);

/// <summary>
/// Thin async wrapper around the UniFFI-generated <see cref="DriveClient"/> and zero-knowledge
/// split-key sign-in functions. Performs zero cryptography in C#: all split-key Argon2id, PQ KEM,
/// AES-256-GCM AAD, AU01 metadata auth, 1 MiB streaming chunking, v2 resume, and BLAKE3 checks
/// execute inside `drive_ffi.dll`.
/// </summary>
public sealed partial class DriveVaultService : IDisposable
{
    private readonly object _gate = new();
    private DriveClient? _client;
    private string? _signedInEmail;
    private string? _sessionToken;

    public bool IsConnected
    {
        get
        {
            lock (_gate)
            {
                return _client is not null;
            }
        }
    }

    public string? SignedInEmail
    {
        get
        {
            lock (_gate)
            {
                return _signedInEmail;
            }
        }
    }

    public string? SessionToken
    {
        get
        {
            lock (_gate)
            {
                return _sessionToken;
            }
        }
    }

    public static string ProbeNativeLibrary()
    {
        using var probe = new DriveClient("http://127.0.0.1:1", "smoke-token", "smoke-password");
        return probe.CipherSuite();
    }

    public static ServerUrlCheck CheckServerUrl(string serverUrl)
    {
        var trimmed = (serverUrl ?? string.Empty).Trim();
        if (!Uri.TryCreate(trimmed, UriKind.Absolute, out var uri) ||
            (uri.Scheme != Uri.UriSchemeHttp && uri.Scheme != Uri.UriSchemeHttps) ||
            string.IsNullOrEmpty(uri.Host) ||
            !string.IsNullOrEmpty(uri.Query) ||
            (uri.Fragment.Length > 0 && !uri.Fragment.StartsWith("#cert=", StringComparison.Ordinal)))
        {
            return new ServerUrlCheck(false, null, "Enter the address of your server, such as drive.example.com.");
        }

        // Plain http:// only for a server on this very PC, as in development. The Rust core checks too.
        if (uri.Scheme == Uri.UriSchemeHttps || uri.IsLoopback)
        {
            return new ServerUrlCheck(true, uri.Host, null);
        }

        return new ServerUrlCheck(false, uri.Host,
            "This address starts with http://, which is not encrypted. Use https:// instead.");
    }

    /// <summary>A certificate the server made itself and nobody trusted yet, or null.</summary>
    internal static Task<UnknownCertificate?> FindUnknownCertificateAsync(string serverUrl) =>
        Task.Run(() =>
        {
            try
            {
                return DriveFfiMethods.FindUnknownCertificate(serverUrl.Trim());
            }
            catch (DriveException)
            {
                // Signing in will say what is wrong.
                return null;
            }
        });

    public static Task<AuthStatusViewModel> CheckServerAuthStatusAsync(string serverUrl) =>
        Task.Run(() =>
        {
            var status = DriveFfiMethods.CheckServerAuthStatus(serverUrl.Trim());
            return new AuthStatusViewModel(status.HasUsers, status.HasKeystore, status.NeedsAdminLogin);
        });

    public static Task CheckStartingPasswordAsync(string serverUrl, string startingPassword) =>
        Task.Run(() => DriveFfiMethods.CheckStartingPassword(serverUrl.Trim(), startingPassword));

    /// <summary>The first sign-in to a new server, with a password of the person's own from then on.</summary>
    public Task<SignedInResult> SetUpAccountAsync(
        string serverUrl, string email, string startingPassword, string password) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.SetUpAccount(trimmedUrl, normalizedEmail, startingPassword, password);
            var suite = AttachSessionClient(trimmedUrl, session.SessionToken, normalizedEmail, session.KekB64);
            return new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite);
        });

    public Task<SignedInResult> SignInAsync(string serverUrl, string email, string password) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.SignInAccount(trimmedUrl, normalizedEmail, password);
            var suite = AttachSessionClient(trimmedUrl, session.SessionToken, normalizedEmail, session.KekB64);
            return new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite);
        });

    public Task<TwoStepSignInResult> BeginTwoStepSignInAsync(string serverUrl, string email, string password) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var result = DriveFfiMethods.BeginTwoStepSignIn(trimmedUrl, normalizedEmail, password);
            if (!result.TwoStepRequired || result.Session is null)
            {
                var session = result.Session
                    ?? throw new InvalidOperationException("The sign-in server returned no session.");
                var suite = AttachSessionClient(trimmedUrl, session.SessionToken, normalizedEmail, session.KekB64);
                return new TwoStepSignInResult(
                    new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite),
                    false,
                    null,
                    null);
            }
            return new TwoStepSignInResult(
                null,
                true,
                result.ChallengeToken,
                result.ChallengeExpiresAt);
        });

    public Task<SignedInResult> CompleteTwoStepSignInAsync(
        string serverUrl,
        string email,
        string password,
        string challengeToken,
        string code) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.CompleteTwoStepSignIn(
                trimmedUrl, normalizedEmail, password, challengeToken, code);
            var suite = AttachSessionClient(trimmedUrl, session.SessionToken, normalizedEmail, session.KekB64);
            return new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite);
        });

    public Task<TwoStepStatusViewModel> GetTwoStepStatusAsync(string serverUrl, string sessionToken) =>
        Task.Run(() =>
        {
            var status = DriveFfiMethods.GetTwoStepStatus(serverUrl.Trim(), sessionToken);
            return new TwoStepStatusViewModel(
                status.Enabled,
                status.SetupPending,
                status.BackupCodesRemaining);
        });

    public Task<TwoStepSetupViewModel> StartTwoStepSetupAsync(
        string serverUrl,
        string sessionToken,
        string email,
        string password) =>
        Task.Run(() =>
        {
            var setup = DriveFfiMethods.StartTwoStepSetup(
                serverUrl.Trim(),
                sessionToken,
                email.Trim().ToLowerInvariant(),
                password);
            return new TwoStepSetupViewModel(
                setup.SecretBase32,
                setup.OtpauthUri,
                setup.ExpiresAt);
        });

    public Task<string[]> ConfirmTwoStepSetupAsync(
        string serverUrl,
        string sessionToken,
        string code) =>
        Task.Run(() => DriveFfiMethods.ConfirmTwoStepSetup(
            serverUrl.Trim(),
            sessionToken,
            code).ToArray());

    public Task DisableTwoStepAsync(
        string serverUrl,
        string sessionToken,
        string email,
        string password,
        string code) =>
        Task.Run(() => DriveFfiMethods.DisableTwoStep(
            serverUrl.Trim(),
            sessionToken,
            email.Trim().ToLowerInvariant(),
            password,
            code));

    public Task<string> CreateRecoveryKeyAsync(
        string serverUrl,
        string sessionToken,
        string email,
        string password) =>
        Task.Run(() =>
            DriveFfiMethods.CreateRecoveryKey(
                serverUrl.Trim(),
                sessionToken,
                email.Trim().ToLowerInvariant(),
                password));

    public Task<SignedInResult> RecoverAccountAsync(
        string serverUrl,
        string email,
        string recoveryKey,
        string newPassword) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.RecoverAccount(
                trimmedUrl,
                normalizedEmail,
                recoveryKey,
                newPassword);
            var suite = AttachSessionClient(
                trimmedUrl,
                session.SessionToken,
                normalizedEmail,
                session.KekB64);
            return new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite);
        });

    public Task<RecoveryOutcomeViewModel> RecoverAccountWithNoticeAsync(
        string serverUrl,
        string email,
        string recoveryKey,
        string newPassword) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var outcome = DriveFfiMethods.RecoverAccountWithNotice(
                trimmedUrl,
                normalizedEmail,
                recoveryKey,
                newPassword);
            var session = outcome.Session;
            var suite = AttachSessionClient(
                trimmedUrl,
                session.SessionToken,
                normalizedEmail,
                session.KekB64);
            return new RecoveryOutcomeViewModel(
                new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite),
                outcome.TwoStepDisabled,
                outcome.Notice);
        });

    public Task<SignedInResult> ChangePasswordAsync(
        string serverUrl,
        string sessionToken,
        string email,
        string currentPassword,
        string newPassword) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.ChangePassword(
                trimmedUrl,
                sessionToken,
                normalizedEmail,
                currentPassword,
                newPassword);
            var suite = AttachSessionClient(
                trimmedUrl,
                session.SessionToken,
                normalizedEmail,
                session.KekB64);
            return new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite);
        });

    /// <summary>For when a device was lost: new keys and a new password, and every device signed out.</summary>
    public Task<SignedInResult> ReplaceKeysAsync(
        string serverUrl,
        string sessionToken,
        string email,
        string currentPassword,
        string newPassword) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.ReplaceVaultKeys(
                trimmedUrl,
                sessionToken,
                normalizedEmail,
                currentPassword,
                newPassword);
            var suite = AttachSessionClient(
                trimmedUrl,
                session.SessionToken,
                normalizedEmail,
                session.KekB64);
            return new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite);
        });

    /// <summary>Delete the account and everything in it from the server, for good.</summary>
    public Task DeleteAccountAsync(string serverUrl, string sessionToken, string email, string password) =>
        Task.Run(() => DriveFfiMethods.DeleteAccount(
            serverUrl.Trim(), sessionToken, email.Trim().ToLowerInvariant(), password));

    public Task<string> RestoreSessionAsync(string serverUrl, string sessionToken, string email, string kekBase64) =>
        Task.Run(() => AttachSessionClient(serverUrl.Trim(), sessionToken, email, kekBase64));

    public Task SignOutAsync() =>
        Task.Run(() =>
        {
            DriveClient? current;
            lock (_gate)
            {
                current = _client;
                _client = null;
                _signedInEmail = null;
                _sessionToken = null;
            }

            if (current is not null)
            {
                try
                {
                    current.SignOut();
                }
                catch
                {
                    // Still sign out locally even if the server is temporarily unreachable.
                }
                finally
                {
                    current.Dispose();
                }
            }
        });

    private string AttachSessionClient(string serverUrl, string sessionToken, string email, string kekBase64)
    {
        var nextClient = DriveClient.FromSession(serverUrl, sessionToken, kekBase64);
        // Notices when the server shows an older copy. Sealed, and kept after signing out.
        nextClient.RememberHistoryIn(Path.Combine(AppSettingsService.AppDataDir, "history"));
        var suite = nextClient.CipherSuite();

        DriveClient? previous;
        lock (_gate)
        {
            previous = _client;
            _client = nextClient;
            _signedInEmail = email;
            _sessionToken = sessionToken;
        }
        previous?.Dispose();

        return suite;
    }

    /// <summary>Go on with what the server has now, after it was restored from a backup.</summary>
    public Task AcceptOlderCopyAsync()
    {
        var client = RequireClient();
        return Task.Run(client.AcceptOlderCopy);
    }

    public Task<IReadOnlyList<DriveItemViewModel>> ListNodesAsync()
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<DriveItemViewModel>>(() =>
        {
            var nodes = client.ListNodes();
            return nodes
                .Select(n => new DriveItemViewModel(
                    n.NodeId,
                    n.ParentId,
                    n.IsDir,
                    n.Name,
                    n.Path,
                    n.SizeBytes,
                    n.MimeType,
                    n.Version,
                    n.UpdatedAt) { Starred = n.Starred })
                .ToList();
        });
    }

    public Task<UploadSummaryViewModel> UploadFileAsync(
        string localPath,
        string fileName,
        string mimeType,
        string? parentId,
        bool resume)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            var res = client.UploadFile(localPath, fileName, mimeType, parentId, resume);
            return new UploadSummaryViewModel(
                res.NodeId,
                res.Version,
                res.ChunkCount,
                res.ResumedSkippedChunks,
                res.SizeBytes,
                res.Blake3Hash,
                res.Replaced);
        });
    }

    /// <summary>Tells whether files have the same contents without downloading them.</summary>
    public Task<string> ContentHashAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.ContentHash(nodeId));
    }

    public Task DownloadFileAsync(string nodeId, string destPath)
    {
        var client = RequireClient();
        return Task.Run(() => client.DownloadFile(nodeId, destPath));
    }

    public Task<ShareResultViewModel> ShareAsync(string nodeId, bool isDir, long? expiresAt, string? password = null)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            var result = isDir
                ? client.ShareFolderWithPassword(nodeId, expiresAt, password)
                : client.ShareFileWithPassword(nodeId, expiresAt, password);
            return new ShareResultViewModel(result.ShareId, result.Url, result.ExpiresAt);
        });
    }

    public Task<IReadOnlyList<SharedLinkViewModel>> ListSharesAsync()
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<SharedLinkViewModel>>(() =>
        {
            var shares = client.ListShares();
            return shares
                .Select(s => new SharedLinkViewModel(
                    s.ShareId,
                    s.NodeId,
                    s.Created,
                    s.Expires,
                    s.Url,
                    s.HasPassword,
                    s.CanChangeEnd))
                .ToList();
        });
    }

    /// <summary>Changes when a link ends, or lets it never end.</summary>
    public Task ChangeShareEndAsync(string shareId, long? expiresAt)
    {
        var client = RequireClient();
        return Task.Run(() => client.ChangeShareEnd(shareId, expiresAt));
    }

    /// <summary>Another password, or none, makes another link and ends the old one.</summary>
    public Task<ShareResultViewModel> ChangeSharePasswordAsync(string shareId, string? password)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            var result = client.ChangeSharePassword(shareId, password);
            return new ShareResultViewModel(result.ShareId, result.Url, result.ExpiresAt);
        });
    }

    public Task RevokeShareAsync(string shareId)
    {
        var client = RequireClient();
        return Task.Run(() => client.RevokeShare(shareId));
    }

    /// <summary>Move an item to the trash, a folder with everything in it.</summary>
    public Task DeleteNodeAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.TrashWithContents(nodeId));
    }

    internal Task<IReadOnlyList<TrashItem>> ListTrashAsync()
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<TrashItem>>(() => client.ListTrash());
    }

    internal Task<TrashRestoreResult> RestoreFromTrashAsync(string nodeId, bool includeContents)
    {
        var client = RequireClient();
        return Task.Run(() => client.RestoreFromTrash(nodeId, includeContents));
    }

    public Task<ulong> DeleteForeverAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.DeleteForever(nodeId));
    }

    public Task<ulong> EmptyTrashAsync()
    {
        var client = RequireClient();
        return Task.Run(() => client.EmptyTrash());
    }

    /// <summary>Store a file a second time, next to the first one.</summary>
    public Task CopyFileAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.CopyFile(nodeId, null));
    }

    public Task<string> CreateFolderAsync(string name, string? parentId)
    {
        var client = RequireClient();
        return Task.Run(() => client.CreateFolder(name, parentId));
    }

    public Task RenameAsync(DriveItemViewModel item, string newName)
    {
        var client = RequireClient();
        return Task.Run(() => client.RenameNode(item.NodeId, newName, item.ParentId));
    }

    public Task MoveAsync(DriveItemViewModel item, string? parentId)
    {
        var client = RequireClient();
        return Task.Run(() => client.MoveNode(item.NodeId, parentId));
    }

    public Task<IReadOnlyList<FileVersionViewModel>> ListVersionsAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<FileVersionViewModel>>(() =>
        {
            var versions = client.ListVersions(nodeId);
            return versions
                .Select(v => new FileVersionViewModel(v.Version, v.SizeBytes, v.ReplacedAt))
                .ToList();
        });
    }

    public Task<ulong> RestoreVersionAsync(string nodeId, ulong version)
    {
        var client = RequireClient();
        return Task.Run(() => client.RestoreVersion(nodeId, version));
    }

    public static bool IsUnauthorized(Exception ex) => ex is DriveException.Unauthorized;

    public static string FormatError(Exception ex) => ErrorText.FormatError(ex);

    private DriveClient RequireClient()
    {
        lock (_gate)
        {
            return _client ?? throw new InvalidOperationException("Not signed in.");
        }
    }

    /// <summary>
    /// Drops the keys and the session from this PC. Calls still running finish first: the client
    /// counts them and is only freed after the last.
    /// </summary>
    public void Dispose()
    {
        DriveClient? current;
        lock (_gate)
        {
            current = _client;
            _client = null;
            _signedInEmail = null;
            _sessionToken = null;
        }
        current?.Dispose();
    }
}
