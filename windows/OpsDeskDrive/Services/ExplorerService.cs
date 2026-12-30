using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text;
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

    /// <summary>Stop syncing and forget the sign-in. The files stay, as for a deleted account.</summary>
    public static Task SignOutAsync() => RunAsync("sign-out", []);

    /// <summary>Which files exist only on this PC, and would be lost by signing out.</summary>
    internal static async Task<BeforeSignOut> BeforeSignOutAsync()
    {
        using var document = JsonDocument.Parse(await RunCaptureAsync("before-sign-out", []));
        var root = document.RootElement;
        return new(
            root.GetProperty("state").GetString() == "ready",
            root.GetProperty("only_here").GetInt32(),
            root.GetProperty("names").EnumerateArray().Select(name => name.GetString()!).ToArray());
    }

    /// <summary>
    /// Take the drive off this PC and forget the sign-in. Files that exist only here go too if
    /// <paramref name="everything"/>. Returns what is still here.
    /// </summary>
    internal static async Task<LeftOnThisPc> SignOutAndRemoveAsync(bool everything)
    {
        var command = everything ? "sign-out-and-remove everything" : "sign-out-and-remove";
        using var document = JsonDocument.Parse(await RunCaptureAsync(command, []));
        var root = document.RootElement;
        return new(
            root.GetProperty("left").EnumerateArray().Select(name => name.GetString()!).ToArray(),
            root.GetProperty("in_bin").GetInt32());
    }

    /// <summary>The folder ids hidden on this PC, from the background program's saved choice.</summary>
    public static async Task<HashSet<string>> GetHiddenFoldersAsync()
    {
        var output = await RunCaptureAsync("get-hidden-folders", []);
        using var document = JsonDocument.Parse(output);
        if (document.RootElement.TryGetProperty("ok", out var ok) && !ok.GetBoolean())
        {
            throw new InvalidOperationException(ReadError(document.RootElement));
        }
        var hidden = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        if (document.RootElement.TryGetProperty("hidden", out var list) &&
            list.ValueKind == JsonValueKind.Array)
        {
            foreach (var value in list.EnumerateArray())
            {
                if (value.GetString() is string id)
                {
                    hidden.Add(id);
                }
            }
        }
        return hidden;
    }

    /// <summary>Save which folders this PC shows. The program refuses folders with pending changes.</summary>
    public static async Task SetHiddenFoldersAsync(IEnumerable<string> hiddenFolderIds)
    {
        var input = JsonSerializer.SerializeToUtf8Bytes(new { hidden = hiddenFolderIds.ToArray() });
        var output = await RunCaptureAsync("set-hidden-folders", input);
        using var document = JsonDocument.Parse(output);
        if (document.RootElement.TryGetProperty("ok", out var ok) && ok.GetBoolean())
        {
            return;
        }
        throw new InvalidOperationException(ReadError(document.RootElement));
    }

    private static string ReadError(JsonElement element)
    {
        var error = element.TryGetProperty("error", out var message) ? message.GetString() : null;
        return string.IsNullOrWhiteSpace(error)
            ? "The folder choice could not be saved."
            : error;
    }

    private static async Task RunAsync(string command, byte[] input)
    {
        using var process = Start(command, capture: false);
        await SendInputAsync(process, input);
        await process.WaitForExitAsync();
        if (process.ExitCode != 0)
        {
            throw new InvalidOperationException(
                "The File Explorer folder could not start or stop. Details are in " + PackageService.DataDir + "\\sync.log.");
        }
    }

    private static async Task<string> RunCaptureAsync(string command, byte[] input)
    {
        using var process = Start(command, capture: true);
        var outputTask = process.StandardOutput.ReadToEndAsync();
        var errorTask = process.StandardError.ReadToEndAsync();
        await SendInputAsync(process, input);
        var output = await outputTask;
        var error = await errorTask;
        await process.WaitForExitAsync();
        if (process.ExitCode != 0)
        {
            throw new InvalidOperationException(
                string.IsNullOrWhiteSpace(error)
                    ? "The File Explorer folder did not answer. Details are in " + PackageService.DataDir + "\\sync.log."
                    : error.Trim());
        }
        return output;
    }

    private static Process Start(string command, bool capture)
    {
        var info = new ProcessStartInfo(
            Path.Combine(ProgramPath(), "OpsDeskDriveSync.exe"),
            command)
        {
            UseShellExecute = false,
            RedirectStandardInput = true,
            CreateNoWindow = true,
        };
        if (capture)
        {
            info.RedirectStandardOutput = true;
            info.RedirectStandardError = true;
            info.StandardOutputEncoding = Encoding.UTF8;
            info.StandardErrorEncoding = Encoding.UTF8;
        }
        return Process.Start(info)
            ?? throw new InvalidOperationException("Windows did not start OpsDeskDriveSync.exe.");
    }

    private static string ProgramPath()
    {
        var dir = AppContext.BaseDirectory;
        if (!File.Exists(Path.Combine(dir, "OpsDeskDriveSync.exe")))
        {
            throw new FileNotFoundException("OpsDeskDriveSync.exe is missing. Reinstall OpsDesk Drive.");
        }
        return dir;
    }

    private static async Task SendInputAsync(Process process, byte[] input)
    {
        await using var stdin = process.StandardInput.BaseStream;
        await stdin.WriteAsync(input);
    }
}
