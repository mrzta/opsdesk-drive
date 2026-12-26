using System.Net.Http;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public sealed record FileRequestCreatedViewModel(string RequestId, string Url, long? ExpiresAt);

public sealed record FileRequestViewModel(
    string RequestId,
    string FolderId,
    ulong MaxFileBytes,
    uint MaxFiles,
    long? ExpiresAt,
    long Created,
    ulong UploadsReceived,
    ulong UploadsPending);

public sealed record ReceivedFileViewModel(
    string UploadId,
    string NodeId,
    string Name,
    ulong SizeBytes,
    string FolderId);

/// <summary>File request links and the files sent through them, all opened inside drive_ffi.dll.</summary>
public sealed partial class DriveVaultService
{
    private static readonly HttpClient RequestManifestHttp = new()
    {
        Timeout = TimeSpan.FromSeconds(10),
    };

    public Task<FileRequestCreatedViewModel> CreateFileRequestAsync(
        string folderId,
        ulong maxFileBytes,
        uint maxFiles,
        long? expiresAt)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            var result = client.CreateFileRequest(folderId, maxFileBytes, maxFiles, expiresAt);
            return new FileRequestCreatedViewModel(result.RequestId, result.Url, result.ExpiresAt);
        });
    }

    public Task<IReadOnlyList<FileRequestViewModel>> ListFileRequestsAsync()
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<FileRequestViewModel>>(() =>
            client.ListFileRequests()
                .Select(request => new FileRequestViewModel(
                    request.RequestId,
                    request.FolderId,
                    request.MaxFileBytes,
                    request.MaxFiles,
                    request.ExpiresAt,
                    request.Created,
                    request.UploadsReceived,
                    request.UploadsPending))
                .ToList());
    }

    public Task DisableFileRequestAsync(string requestId)
    {
        var client = RequireClient();
        return Task.Run(() => client.DisableFileRequest(requestId));
    }

    public Task<IReadOnlyList<ReceivedFileViewModel>> FetchFileRequestUploadsAsync(string requestId)
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<ReceivedFileViewModel>>(() =>
            client.FetchFileRequestUploads(requestId)
                .Select(file => new ReceivedFileViewModel(
                    file.UploadId,
                    file.NodeId,
                    file.Name,
                    file.SizeBytes,
                    file.FolderId))
                .ToList());
    }

    /// <summary>
    /// Rebuild the shareable link for a still-active request from its public manifest. The server
    /// never sees the fragment; it is derived from the public key it already serves.
    /// </summary>
    public async Task<string?> GetFileRequestLinkAsync(
        string serverUrl,
        string requestId,
        CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(serverUrl) || string.IsNullOrWhiteSpace(requestId))
        {
            return null;
        }

        var url = $"{serverUrl.Trim().TrimEnd('/')}/api/v1/request/{Uri.EscapeDataString(requestId)}";
        try
        {
            using var response = await RequestManifestHttp.GetAsync(url, cancellationToken);
            if (!response.IsSuccessStatusCode)
            {
                return null;
            }
            var json = await response.Content.ReadAsStringAsync(cancellationToken);
            return FileRequestRules.LinkFromManifest(serverUrl, requestId, json);
        }
        catch (Exception ex) when (ex is not OperationCanceledException || !cancellationToken.IsCancellationRequested)
        {
            return null;
        }
    }
}
