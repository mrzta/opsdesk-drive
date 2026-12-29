using System;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;

namespace OpsDeskDrive.Services;

public sealed record ProblemReport(byte[] ZipBytes, string PreviewText);

/// <summary>
/// Asks the background program to build a cleaned problem report. Everything stays on this
/// device; the user sees the report before choosing where to save it.
/// </summary>
public static class ProblemReportService
{
    public static async Task<ProblemReport> CreateAsync()
    {
        var program = Path.Combine(AppContext.BaseDirectory, "OpsDeskDriveSync.exe");
        if (!File.Exists(program))
        {
            throw new InvalidOperationException("OpsDeskDriveSync.exe is missing. Reinstall OpsDesk Drive.");
        }

        var tempPath = Path.Combine(
            Path.GetTempPath(),
            $"OpsDeskDrive-problem-{Guid.NewGuid():N}.zip");
        try
        {
            var windowsVersion = RuntimeInformation.OSDescription;
            if (string.IsNullOrWhiteSpace(windowsVersion))
            {
                windowsVersion = Environment.OSVersion.VersionString;
            }
            if (string.IsNullOrWhiteSpace(windowsVersion))
            {
                windowsVersion = "Windows (version unknown)";
            }

            var start = new ProcessStartInfo
            {
                FileName = program,
                UseShellExecute = false,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                CreateNoWindow = true,
            };
            start.ArgumentList.Add("problem-report");
            start.ArgumentList.Add(tempPath);
            start.ArgumentList.Add(AutoUpdateService.GetCurrentVersionString());
            start.ArgumentList.Add(windowsVersion);

            using var process = Process.Start(start)
                ?? throw new InvalidOperationException("Windows did not start OpsDeskDriveSync.exe.");
            var output = process.StandardOutput.ReadToEndAsync();
            var errors = process.StandardError.ReadToEndAsync();
            await process.WaitForExitAsync();
            _ = await output;
            _ = await errors;
            if (process.ExitCode != 0 || !File.Exists(tempPath))
            {
                throw new InvalidOperationException("The problem report could not be created. Try again.");
            }

            var bytes = await File.ReadAllBytesAsync(tempPath);
            using var archive = new ZipArchive(new MemoryStream(bytes, writable: false), ZipArchiveMode.Read);
            var preview = new StringBuilder();
            foreach (var entry in archive.Entries)
            {
                if (preview.Length > 0)
                {
                    preview.AppendLine();
                }
                preview.Append("=== ").Append(entry.FullName).AppendLine(" ===");
                using var reader = new StreamReader(entry.Open(), Encoding.UTF8);
                preview.Append(await reader.ReadToEndAsync());
                if (preview.Length > 0 && preview[^1] != '\n')
                {
                    preview.AppendLine();
                }
            }
            return new ProblemReport(bytes, preview.ToString());
        }
        finally
        {
            try
            {
                if (File.Exists(tempPath))
                {
                    File.Delete(tempPath);
                }
            }
            catch
            {
                // Best effort; this is only a temporary copy of the report.
            }
        }
    }

    public static Task WriteFileAsync(string path, byte[] bytes) =>
        File.WriteAllBytesAsync(path, bytes);
}
