using System.Net.Http;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;

namespace OpsDeskDrive.Services;

/// <summary>
/// Thin async wrapper around the UniFFI-generated <see cref="DriveClient"/>.
/// Performs zero cryptography in C#: all PQ KEM, AES-256-GCM AAD, AU01 metadata auth,
/// 1 MiB streaming chunking, v2 resume derivation, BLAKE3 verification, and HTTP calls
/// execute inside `drive_ffi.dll`.
/// </summary>
public sealed class DriveVaultService : IDisposable
{
    private static readonly HttpClient HealthHttpClient = new()
    {
        Timeout = TimeSpan.FromSeconds(8),
    };

    private readonly object _gate = new();
    private DriveClient? _client;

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

    public static string ProbeNativeLibrary()
    {
        using var probe = new DriveClient("http://127.0.0.1:1", "smoke-token", "smoke-password");
        return probe.CipherSuite();
    }

    public static async Task<(bool Ok, string Message)> TestServerHealthAsync(string serverUrl)
    {
        var trimmed = (serverUrl ?? string.Empty).Trim().TrimEnd('/');
        if (!Uri.TryCreate(trimmed, UriKind.Absolute, out var uri) ||
            (uri.Scheme != Uri.UriSchemeHttp && uri.Scheme != Uri.UriSchemeHttps))
        {
            return (false, "Enter a valid http:// or https:// server URL.");
        }

        try
        {
            using var resp = await HealthHttpClient.GetAsync($"{trimmed}/healthz");
            if (resp.IsSuccessStatusCode)
            {
                return (true, $"Connected! Server responded HTTP {(int)resp.StatusCode} on /healthz.");
            }

            return (false, $"Server responded HTTP {(int)resp.StatusCode} ({resp.ReasonPhrase}) on /healthz.");
        }
        catch (Exception ex)
        {
            return (false, $"Could not reach {trimmed}/healthz: {ex.Message}");
        }
    }

    public string Connect(string serverUrl, string? apiToken, string password)
    {
        var token = string.IsNullOrWhiteSpace(apiToken) ? null : apiToken.Trim();
        var nextClient = new DriveClient(serverUrl.Trim(), token, password);
        var suite = nextClient.CipherSuite();

        DriveClient? previous;
        lock (_gate)
        {
            previous = _client;
            _client = nextClient;
        }
        previous?.Dispose();

        return suite;
    }

    public Task InitKeystoreAsync(bool force)
    {
        var client = RequireClient();
        return Task.Run(() => client.InitKeystore(force));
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

    public static bool IsKeystoreAlreadyExists(Exception ex) =>
        ex is DriveException.KeystoreAlreadyExists;

    public static string FormatError(Exception ex) =>
        ex switch
        {
            DriveException.Unauthorized e => $"Unauthorized (check API token): {e.message}",
            DriveException.NotFound e => $"Not found: {e.message}",
            DriveException.KeystoreAlreadyExists => "Keystore already exists on the server.",
            DriveException.Crypto e => $"Decryption/crypto failed (check vault password): {e.message}",
            DriveException.Integrity e => $"Integrity verification failed: {e.message}",
            DriveException.Network e => $"Network error: {e.message}",
            DriveException.Server e => $"Server error (HTTP {e.status}): {e.message}",
            DriveException.InvalidArgument e => $"Invalid input: {e.message}",
            DriveException.Io e => $"File I/O error: {e.message}",
            _ => ex.Message,
        };

    private DriveClient RequireClient()
    {
        lock (_gate)
        {
            return _client ?? throw new InvalidOperationException("Not connected. Enter server details and unlock first.");
        }
    }

    public void Dispose()
    {
        DriveClient? current;
        lock (_gate)
        {
            current = _client;
            _client = null;
        }
        current?.Dispose();
    }
}
