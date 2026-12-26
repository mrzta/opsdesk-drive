namespace OpsDeskDrive.Services;

/// <summary>Remembers whether the details pane was open, separately from the rest of the settings.</summary>
public static class DetailsPanePreference
{
    private static string FilePath => Path.Combine(AppSettingsService.AppDataDir, "details-pane.txt");

    public static bool Load()
    {
        try
        {
            return File.Exists(FilePath) && File.ReadAllText(FilePath).Trim() == "open";
        }
        catch
        {
            return false;
        }
    }

    public static void Save(bool open)
    {
        try
        {
            Directory.CreateDirectory(AppSettingsService.AppDataDir);
            File.WriteAllText(FilePath, open ? "open" : "closed");
        }
        catch
        {
            // A remembered pane is not worth interrupting the user for.
        }
    }
}
