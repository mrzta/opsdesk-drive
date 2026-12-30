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
    ulong UploadsPending,
    bool Ended);

/// <param name="FolderId">Empty if it was saved at the top, because the folder is gone or in the trash.</param>
public sealed record ReceivedFileViewModel(
    string UploadId,
    string NodeId,
    string Name,
    ulong SizeBytes,
    string FolderId);

/// <summary>File request links and the files sent through them, all opened inside drive_ffi.dll.</summary>
public sealed partial class DriveVaultService
{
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
                    request.UploadsPending,
                    request.Ended))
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
    /// The link of a request that still accepts files, or null if there is none to show. The part
    /// after "#" comes from this vault's own key, so the server cannot have it name another key.
    /// </summary>
    public Task<string?> GetFileRequestLinkAsync(string requestId)
    {
        var client = RequireClient();
        return Task.Run(() =>
        {
            try
            {
                return client.FileRequestLink(requestId);
            }
            catch (DriveException)
            {
                return null;
            }
        });
    }
}
