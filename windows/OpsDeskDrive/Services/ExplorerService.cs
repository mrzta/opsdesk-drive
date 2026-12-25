using System;
using System.Diagnostics;
using System.IO;
using System.Text.Json;
using System.Threading.Tasks;

namespace OpsDeskDrive.Services;

/// <summary>
/// Starts the background program that shows the vault as a folder in File Explorer.
/// </summary>
public static class ExplorerService
{
    /// <summary>
    /// Hand a working sign-in to the background program, which keeps it in Windows Credential
    /// Manager. It is sent through standard input because other programs can read arguments.
    /// </summary>
    public static Task SignInAsync(string server, string sessionToken, string kekBase64) =>
        RunAsync("sign-in", JsonSerializer.SerializeToUtf8Bytes(
            new { server, session_token = sessionToken, kek = kekBase64 }));

    /// <summary>Stop syncing and forget the sign-in. Downloaded files stay on this device.</summary>
    public static Task SignOutAsync() => RunAsync("sign-out", []);

    private static async Task RunAsync(string command, byte[] input)
    {
        var program = Path.Combine(AppContext.BaseDirectory, "OpsDeskDriveSync.exe");
        if (!File.Exists(program))
        {
            throw new FileNotFoundException("OpsDeskDriveSync.exe is missing. Reinstall OpsDesk Drive.");
        }

        using var process = Process.Start(new ProcessStartInfo(program, command)
        {
            UseShellExecute = false,
            RedirectStandardInput = true,
            CreateNoWindow = true,
        }) ?? throw new InvalidOperationException("Windows did not start OpsDeskDriveSync.exe.");
        await using (var stdin = process.StandardInput.BaseStream)
        {
            await stdin.WriteAsync(input);
        }
        await process.WaitForExitAsync();
        if (process.ExitCode != 0)
        {
            throw new InvalidOperationException(
                "The File Explorer folder could not start or stop. Details are in %LOCALAPPDATA%\\OpsDeskDrive\\sync.log.");
        }
    }
}
