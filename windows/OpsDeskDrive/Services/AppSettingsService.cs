using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;

namespace OpsDeskDrive.Services;

public sealed class SavedSessionCredentials
{
    public string SessionToken { get; set; } = string.Empty;
    public string Email { get; set; } = string.Empty;
    public string KekBase64 { get; set; } = string.Empty;
}

public sealed class AppSettings
{
    public string ServerUrl { get; set; } = AppSettingsService.DefaultServerUrl;
    public string Email { get; set; } = string.Empty;
    public bool KeepSignedIn { get; set; } = true;
    public bool WelcomeStepsSeen { get; set; }
    public string? EncryptedSessionBase64 { get; set; }
    public bool AutoCheckUpdates { get; set; } = true;
    public bool AutoDownloadUpdates { get; set; } = true;
    public string GitHubRepo { get; set; } = "mrzta/opsdesk-drive";
    public string? EncryptedGitHubTokenBase64 { get; set; }
    /// <summary>To notice that an update was installed since the last start.</summary>
    public string? LastRunVersion { get; set; }
    /// <summary>Zero means no limit. Used by the background folder sync.</summary>
    public long MaxUploadBytesPerSecond { get; set; }
    /// <summary>Zero means no limit. Used by the background folder sync.</summary>
    public long MaxDownloadBytesPerSecond { get; set; }
    public bool PauseOnMeteredConnections { get; set; } = true;
    public bool PauseOnBatterySaver { get; set; } = true;
    /// <summary>File and folder patterns the background folder sync leaves out. Used by drive-sync.</summary>
    public List<string> IgnorePatterns { get; set; } = new();
    /// <summary>Turn files that have not been opened for a while back into online-only. Off by default.</summary>
    public bool FreeUpSpace { get; set; }
    /// <summary>Days without opening before a file is made online-only: 14, 30 or 60.</summary>
    public int FreeUpSpaceAfterDays { get; set; } = 30;
    /// <summary>Always free up space when less than this much disk space is free. Zero turns this off.</summary>
    public long FreeUpSpaceBelowFreeBytes { get; set; } = 1024L * 1024 * 1024;
    /// <summary>Whether the Files page shows tiles instead of rows.</summary>
    public bool FilesGridView { get; set; }
    /// <summary>How large the Photos page shows them.</summary>
    public double PhotoSize { get; set; } = 190;
    /// <summary>Whether this PC looks at the photos, to find them by what they show.</summary>
    public bool PhotoSearch { get; set; }
    public int? WindowX { get; set; }
    public int? WindowY { get; set; }
    public int? WindowWidth { get; set; }
    public int? WindowHeight { get; set; }
    public bool WindowIsMaximized { get; set; }
}

/// <summary>
/// Persists client preferences under %LocalAppData%\OpsDeskDrive\settings.json.
/// Saved sign-in sessions and optional GitHub update tokens are encrypted per-Windows-user
/// with Windows DPAPI (CryptProtectData, CurrentUser scope) and never written in plaintext.
/// </summary>
public static class AppSettingsService
{
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        WriteIndented = true,
    };

    /// <summary>Empty unless this build was given a server to fill in (OpsDeskDrive.csproj).</summary>
    public static string DefaultServerUrl { get; } =
        typeof(AppSettingsService).Assembly
            .GetCustomAttributes<AssemblyMetadataAttribute>()
            .FirstOrDefault(a => a.Key == "DefaultServerUrl")?.Value ?? string.Empty;

    public static string AppDataDir =>
        Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "OpsDeskDrive");

    private static string SettingsPath => Path.Combine(AppDataDir, "settings.json");

    public static AppSettings Load()
    {
        try
        {
            if (!File.Exists(SettingsPath))
            {
                return new AppSettings();
            }

            var json = File.ReadAllText(SettingsPath);
            var parsed = JsonSerializer.Deserialize<AppSettings>(json, JsonOptions);
            if (parsed is null)
            {
                return new AppSettings();
            }

            // Versions up to 0.1.11 offered 127.0.0.1, which only suits someone signed in there.
            parsed.ServerUrl = AppSettingsMigration.MigrateServerUrl(
                parsed.ServerUrl,
                parsed.EncryptedSessionBase64,
                DefaultServerUrl);
            parsed.GitHubRepo = AppSettingsMigration.MigrateGitHubRepo(parsed.GitHubRepo);

            return parsed;
        }
        catch
        {
            return new AppSettings();
        }
    }

    public static void Save(AppSettings settings)
    {
        try
        {
            Directory.CreateDirectory(AppDataDir);
            var json = JsonSerializer.Serialize(settings, JsonOptions);
            // Swapped in whole, so that a crash or another reader never meets half a file.
            var next = $"{SettingsPath}.{Environment.ProcessId}.tmp";
            File.WriteAllText(next, json);
            File.Move(next, SettingsPath, overwrite: true);
        }
        catch
        {
            // Non-fatal: app can still run if local settings directory is read-only.
        }
    }

    public static SavedSessionCredentials? GetSavedSession(AppSettings settings)
    {
        if (string.IsNullOrWhiteSpace(settings.EncryptedSessionBase64))
        {
            return null;
        }

        var json = DpapiSecretStore.UnprotectString(settings.EncryptedSessionBase64);
        if (string.IsNullOrWhiteSpace(json))
        {
            return null;
        }

        try
        {
            var creds = JsonSerializer.Deserialize<SavedSessionCredentials>(json);
            if (creds is null ||
                string.IsNullOrWhiteSpace(creds.SessionToken) ||
                string.IsNullOrWhiteSpace(creds.Email) ||
                string.IsNullOrWhiteSpace(creds.KekBase64))
            {
                return null;
            }
            return creds;
        }
        catch
        {
            return null;
        }
    }

    public static void SetSavedSession(AppSettings settings, SavedSessionCredentials? creds)
    {
        if (creds is null)
        {
            settings.EncryptedSessionBase64 = null;
            return;
        }

        var json = JsonSerializer.Serialize(creds);
        settings.EncryptedSessionBase64 = DpapiSecretStore.ProtectString(json);
    }

    public static string? GetGitHubToken(AppSettings settings)
    {
        if (string.IsNullOrWhiteSpace(settings.EncryptedGitHubTokenBase64))
        {
            return null;
        }

        return DpapiSecretStore.UnprotectString(settings.EncryptedGitHubTokenBase64);
    }

    public static void SetGitHubToken(AppSettings settings, string? token)
    {
        if (string.IsNullOrWhiteSpace(token))
        {
            settings.EncryptedGitHubTokenBase64 = null;
            return;
        }

        settings.EncryptedGitHubTokenBase64 = DpapiSecretStore.ProtectString(token.Trim());
    }
}

/// <summary>
/// Minimal Win32 DPAPI wrapper (CurrentUser scope) so saved sessions and optional GitHub
/// release tokens are protected by the user's Windows account and never written in plaintext.
/// </summary>
public static class DpapiSecretStore
{
    private const uint CryptProtectUiForbidden = 0x01;

    [StructLayout(LayoutKind.Sequential)]
    private struct DataBlob
    {
        public int cbData;
        public IntPtr pbData;
    }

    public static string? ProtectString(string plaintext)
    {
        var inputBytes = Encoding.UTF8.GetBytes(plaintext);
        var inHandle = GCHandle.Alloc(inputBytes, GCHandleType.Pinned);
        var outBlob = default(DataBlob);
        try
        {
            var inBlob = new DataBlob
            {
                cbData = inputBytes.Length,
                pbData = inHandle.AddrOfPinnedObject(),
            };

            if (!CryptProtectData(
                    ref inBlob,
                    "OpsDeskDrive",
                    IntPtr.Zero,
                    IntPtr.Zero,
                    IntPtr.Zero,
                    CryptProtectUiForbidden,
                    out outBlob))
            {
                return null;
            }

            var protectedBytes = new byte[outBlob.cbData];
            Marshal.Copy(outBlob.pbData, protectedBytes, 0, outBlob.cbData);
            return Convert.ToBase64String(protectedBytes);
        }
        finally
        {
            Array.Clear(inputBytes, 0, inputBytes.Length);
            inHandle.Free();
            if (outBlob.pbData != IntPtr.Zero)
            {
                LocalFree(outBlob.pbData);
            }
        }
    }

    public static string? UnprotectString(string base64Ciphertext)
    {
        byte[] cipherBytes;
        try
        {
            cipherBytes = Convert.FromBase64String(base64Ciphertext);
        }
        catch
        {
            return null;
        }

        var inHandle = GCHandle.Alloc(cipherBytes, GCHandleType.Pinned);
        var outBlob = default(DataBlob);
        try
        {
            var inBlob = new DataBlob
            {
                cbData = cipherBytes.Length,
                pbData = inHandle.AddrOfPinnedObject(),
            };

            if (!CryptUnprotectData(
                    ref inBlob,
                    IntPtr.Zero,
                    IntPtr.Zero,
                    IntPtr.Zero,
                    IntPtr.Zero,
                    CryptProtectUiForbidden,
                    out outBlob))
            {
                return null;
            }

            var plainBytes = new byte[outBlob.cbData];
            try
            {
                Marshal.Copy(outBlob.pbData, plainBytes, 0, outBlob.cbData);
                return Encoding.UTF8.GetString(plainBytes);
            }
            finally
            {
                Array.Clear(plainBytes, 0, plainBytes.Length);
            }
        }
        finally
        {
            inHandle.Free();
            if (outBlob.pbData != IntPtr.Zero)
            {
                LocalFree(outBlob.pbData);
            }
        }
    }

    [DllImport("crypt32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CryptProtectData(
        ref DataBlob pDataIn,
        string? szDataDescr,
        IntPtr pOptionalEntropy,
        IntPtr pvReserved,
        IntPtr pPromptStruct,
        uint dwFlags,
        out DataBlob pDataOut);

    [DllImport("crypt32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CryptUnprotectData(
        ref DataBlob pDataIn,
        IntPtr ppszDataDescr,
        IntPtr pOptionalEntropy,
        IntPtr pvReserved,
        IntPtr pPromptStruct,
        uint dwFlags,
        out DataBlob pDataOut);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LocalFree(IntPtr hMem);
}
