using System.Net;
using System.Net.Sockets;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;

namespace OpsDeskDrive.Services;

public sealed record AuthStatusViewModel(bool HasUsers, bool HasKeystore);
public sealed record ServerUrlCheck(bool IsValid, bool UsesInsecureHttp, string? Host, string? ErrorMessage);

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

public sealed record SharedLinkViewModel(
    string ShareId,
    string NodeId,
    long Created,
    long? Expires);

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
            !string.IsNullOrEmpty(uri.Fragment))
        {
            return new ServerUrlCheck(false, false, null,
                "Enter a valid https:// server address (or http:// for localhost or a private network address).");
        }

        if (uri.Scheme == Uri.UriSchemeHttps)
        {
            return new ServerUrlCheck(true, false, uri.Host, null);
        }

        if (IsLocalOrPrivateHost(uri))
        {
            return new ServerUrlCheck(true, true, uri.Host, null);
        }

        return new ServerUrlCheck(false, false, uri.Host,
            "Plain http:// is only allowed for localhost or private network addresses. Use https:// for this server.");
    }

    private static bool IsLocalOrPrivateHost(Uri uri)
    {
        var host = uri.Host.Trim('[', ']');
        if (IPAddress.TryParse(host, out var address))
        {
            return IsLocalOrPrivateAddress(address);
        }
        return string.Equals(uri.Host.TrimEnd('.'), "localhost", StringComparison.OrdinalIgnoreCase);
    }

    private static bool IsLocalOrPrivateAddress(IPAddress address)
    {
        if (address.AddressFamily == AddressFamily.InterNetwork)
        {
            var b = address.GetAddressBytes();
            return b[0] == 10 ||
                (b[0] == 172 && b[1] >= 16 && b[1] <= 31) ||
                (b[0] == 192 && b[1] == 168) ||
                (b[0] == 100 && b[1] >= 64 && b[1] <= 127) ||
                (b[0] == 169 && b[1] == 254) ||
                b[0] == 127;
        }

        if (address.AddressFamily == AddressFamily.InterNetworkV6)
        {
            if (address.IsIPv4MappedToIPv6)
            {
                return IsLocalOrPrivateAddress(address.MapToIPv4());
            }
            if (IPAddress.IsLoopback(address))
            {
                return true;
            }
            var b = address.GetAddressBytes();
            var uniqueLocal = (b[0] & 0xfe) == 0xfc;
            var linkLocal = b[0] == 0xfe && (b[1] & 0xc0) == 0x80;
            return uniqueLocal || linkLocal;
        }

        return false;
    }

    public static Task<AuthStatusViewModel> CheckServerAuthStatusAsync(string serverUrl) =>
        Task.Run(() =>
        {
            var status = DriveFfiMethods.CheckServerAuthStatus(serverUrl.Trim());
            return new AuthStatusViewModel(status.HasUsers, status.HasKeystore);
        });

    public Task<SignedInResult> RegisterAccountAsync(string serverUrl, string email, string password) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.RegisterAccount(trimmedUrl, normalizedEmail, password);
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

    public Task<SignedInResult> UpgradeVaultAsync(
        string serverUrl,
        string apiToken,
        string vaultPassword,
        string email,
        string newPassword) =>
        Task.Run(() =>
        {
            var trimmedUrl = serverUrl.Trim();
            var normalizedEmail = email.Trim().ToLowerInvariant();
            var session = DriveFfiMethods.UpgradeVault(
                trimmedUrl,
                apiToken,
                vaultPassword,
                normalizedEmail,
                newPassword);
            var suite = AttachSessionClient(
                trimmedUrl,
                session.SessionToken,
                normalizedEmail,
                session.KekB64);
            return new SignedInResult(session.SessionToken, normalizedEmail, session.KekB64, suite);
        });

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
                    n.UpdatedAt))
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
                res.Blake3Hash);
        });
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
                    s.Expires))
                .ToList();
        });
    }

    public Task RevokeShareAsync(string shareId)
    {
        var client = RequireClient();
        return Task.Run(() => client.RevokeShare(shareId));
    }

    public Task DeleteNodeAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.DeleteNode(nodeId));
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
