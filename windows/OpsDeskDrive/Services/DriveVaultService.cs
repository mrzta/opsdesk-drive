using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;

namespace OpsDeskDrive.Services;

public sealed record AuthStatusViewModel(bool HasUsers, bool HasKeystore);

public sealed record SignedInResult(string SessionToken, string Email, string KekBase64, string CipherSuite);

/// <summary>
/// Thin async wrapper around the UniFFI-generated <see cref="DriveClient"/> and zero-knowledge
/// split-key sign-in functions. Performs zero cryptography in C#: all split-key Argon2id, PQ KEM,
/// AES-256-GCM AAD, AU01 metadata auth, 1 MiB streaming chunking, v2 resume, and BLAKE3 checks
/// execute inside `drive_ffi.dll`.
/// </summary>
public sealed class DriveVaultService : IDisposable
{
    private readonly object _gate = new();
    private DriveClient? _client;
    private string? _signedInEmail;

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

    public static string ProbeNativeLibrary()
    {
        using var probe = new DriveClient("http://127.0.0.1:1", "smoke-token", "smoke-password");
        return probe.CipherSuite();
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

    public Task DeleteNodeAsync(string nodeId)
    {
        var client = RequireClient();
        return Task.Run(() => client.DeleteNode(nodeId));
    }

    public Task<IReadOnlyList<SyncEventViewModel>> ListChangesAsync(long sinceSeq = 0, uint limit = 100)
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<SyncEventViewModel>>(() =>
        {
            var events = client.ListChanges(sinceSeq, limit);
            return events
                .Select(e => new SyncEventViewModel(e.SeqId, e.NodeId, e.Action, e.CreatedAt))
                .ToList();
        });
    }

    public static bool IsUnauthorized(Exception ex) => ex is DriveException.Unauthorized;

    public static string FormatError(Exception ex) =>
        ex switch
        {
            DriveException.Unauthorized => "Incorrect email or password (or session expired).",
            DriveException.NotFound e => e.message,
            DriveException.KeystoreAlreadyExists => "A vault already exists on this server.",
            DriveException.Crypto e => $"Decryption failed (check password): {e.message}",
            DriveException.Integrity e => $"Integrity verification failed: {e.message}",
            DriveException.Network e => $"Could not reach server: {e.message}",
            DriveException.Server e => $"Server error (HTTP {e.status}): {e.message}",
            DriveException.InvalidArgument e => e.message,
            DriveException.Io e => $"File I/O error: {e.message}",
            _ => ex.Message,
        };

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
        }
        current?.Dispose();
    }
}
