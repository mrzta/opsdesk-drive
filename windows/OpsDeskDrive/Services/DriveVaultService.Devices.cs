using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>The signed-in devices. Names are encrypted and decrypted inside drive_ffi.dll.</summary>
public sealed partial class DriveVaultService
{
    internal Task<IReadOnlyList<DeviceSummary>> ListDevicesAsync()
    {
        var client = RequireClient();
        return Task.Run<IReadOnlyList<DeviceSummary>>(() => client.ListDevices());
    }

    public Task RegisterDeviceAsync()
    {
        var client = RequireClient();
        return Task.Run(() => client.RegisterDevice(Environment.MachineName, "Windows"));
    }

    public Task SignOutDeviceAsync(string deviceId)
    {
        var client = RequireClient();
        return Task.Run(() => client.SignOutDevice(deviceId));
    }
}
