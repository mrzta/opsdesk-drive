using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading.Tasks;

namespace OpsDeskDrive.Services;

/// <summary>What the background program last reported in status.json.</summary>
public sealed record SyncStatus(
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("message")] string Message,
    [property: JsonPropertyName("activity")] IReadOnlyList<string> Activity,
    [property: JsonPropertyName("files_left")] int FilesLeft);

/// <summary>Reads how syncing is going and asks the background program to sync or pause.</summary>
public static class SyncStatusService
{
    private static string StatusPath => Path.Combine(AppSettingsService.AppDataDir, "status.json");

    /// <summary>
    /// Whether the background program is there. The status file alone cannot tell, because it
    /// stays behind when the program stops.
    /// </summary>
    public static bool IsRunning() => FindWindowW("OpsDeskDriveSync", null) != IntPtr.Zero;

    /// <summary>Null if there is nothing to read yet.</summary>
    public static SyncStatus? Read()
    {
        try
        {
            // The program replaces the file while this reads it, which needs FileShare.Delete.
            using var file = new FileStream(
                StatusPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            var status = JsonSerializer.Deserialize<SyncStatus>(file);
            return status is { State: not null, Message: not null, Activity: not null }
                ? status
                : null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException)
        {
            return null;
        }
    }

    /// <summary>Send "sync-now", "pause" or "resume".</summary>
    public static async Task SendAsync(string command)
    {
        var program = Path.Combine(AppContext.BaseDirectory, "OpsDeskDriveSync.exe");
        using var process = Process.Start(new ProcessStartInfo(program, command)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
        }) ?? throw new InvalidOperationException("Windows did not start OpsDeskDriveSync.exe.");
        await process.WaitForExitAsync();
        if (process.ExitCode != 0)
        {
            throw new InvalidOperationException("Syncing is not running.");
        }
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr FindWindowW(string className, string? windowName);
}
