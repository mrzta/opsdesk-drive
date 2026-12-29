namespace OpsDeskDrive.Services;

/// <summary>Finds an item of the drive in the folder that File Explorer shows.</summary>
public static class LocalPath
{
    /// <summary>
    /// The full path of an item such as "/Work/Notes.txt" in the folder, or null if that would be
    /// outside it.
    /// </summary>
    public static string? For(string folder, string drivePath)
    {
        var parts = drivePath.Split(['/', '\\'], StringSplitOptions.RemoveEmptyEntries);
        // Windows ignores dots and spaces at the end of a name, so ".. " also means the folder above.
        if (parts.Length == 0 || parts.Any(part => part.Contains(':') || part.TrimEnd('.', ' ').Length == 0))
        {
            return null;
        }
        return folder.TrimEnd('\\') + "\\" + string.Join('\\', parts);
    }
}
