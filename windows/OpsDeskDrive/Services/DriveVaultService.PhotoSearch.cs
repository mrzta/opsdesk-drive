using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public sealed partial class DriveVaultService
{
    internal PhotoSearch OpenPhotoSearch(string folder, uint model, ushort dimensions) =>
        RequireClient().OpenPhotoSearch(folder, model, dimensions);

    internal void FetchPhotoModel(string folder, TransferProgress progress) =>
        RequireClient().FetchPhotoModel(folder, progress);
}
