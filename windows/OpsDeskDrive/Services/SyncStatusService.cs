using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading.Tasks;

namespace OpsDeskDrive.Services;

/// <summary>A folder on this PC that is or can be backed up.</summary>
public sealed record BackupFolder(
    [property: JsonPropertyName("path")] string Path,
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("on")] bool On,
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("message")] string Message,
    [property: JsonPropertyName("missing")] int Missing);

public sealed record BackupStatus(
    [property: JsonPropertyName("folders")] IReadOnlyList<BackupFolder> Folders,
    [property: JsonPropertyName("notice")] string? Notice,
    [property: JsonPropertyName("requests")] long Requests);

/// <summary>How a shared folder is doing in File Explorer, where each has a folder of its own.</summary>
public sealed record SharedFolderStatus(
    [property: JsonPropertyName("id")] string Id,
    [property: JsonPropertyName("folder")] string? Folder,
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("message")] string Message);

/// <summary>What the background program last reported in status.json.</summary>
public sealed record SyncStatus(
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("message")] string Message,
    [property: JsonPropertyName("activity")] IReadOnlyList<string> Activity,
    [property: JsonPropertyName("files_left")] int FilesLeft,
    [property: JsonPropertyName("backup")] BackupStatus? Backup,
    [property: JsonPropertyName("waiting")] bool Waiting = false,
    [property: JsonPropertyName("folder")] string? Folder = null,
    [property: JsonPropertyName("shared")] IReadOnlyList<SharedFolderStatus>? Shared = null);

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

    /// <summary>Send "sync-now", "pause", "resume", "accept-older-copy" or one of the "backup-" commands.</summary>
    public static async Task SendAsync(string command, params string[] arguments)
    {
        var program = Path.Combine(AppContext.BaseDirectory, "OpsDeskDriveSync.exe");
        using var process = Process.Start(new ProcessStartInfo(program, (string[])[command, .. arguments])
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
