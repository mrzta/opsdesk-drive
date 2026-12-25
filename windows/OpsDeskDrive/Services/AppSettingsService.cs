using System.Text.Json;

namespace OpsDeskDrive.Services;

public sealed class AppSettings
{
    public string ServerUrl { get; set; } = "http://127.0.0.1:8080";
    public bool OnboardingCompleted { get; set; }
}

/// <summary>
/// Persists non-secret client preferences (Server URL and onboarding state) under
/// %LocalAppData%\OpsDeskDrive\settings.json. Never stores vault passwords on disk.
/// </summary>
public static class AppSettingsService
{
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        WriteIndented = true,
    };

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

            if (string.IsNullOrWhiteSpace(parsed.ServerUrl))
            {
                parsed.ServerUrl = "http://127.0.0.1:8080";
            }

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
            File.WriteAllText(SettingsPath, json);
        }
        catch
        {
            // Non-fatal: app can still run if local settings directory is read-only.
        }
    }
}
