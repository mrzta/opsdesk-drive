namespace OpsDeskDrive.Services;

/// <summary>Which files are small enough and in a format the thumbnail decoder can read.</summary>
public static class ThumbnailRules
{
    public const ulong MaxBytes = 20UL * 1024UL * 1024UL;

    private static readonly HashSet<string> PictureExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".tif", ".tiff", ".ico", ".webp",
    };

    private static readonly HashSet<string> PictureMimes = new(StringComparer.OrdinalIgnoreCase)
    {
        "image/png", "image/jpeg", "image/gif", "image/bmp", "image/tiff",
        "image/x-icon", "image/vnd.microsoft.icon", "image/webp",
    };

    public static bool CanThumbnail(bool isDir, string? name, string? mimeType, ulong sizeBytes)
    {
        if (isDir || sizeBytes == 0 || sizeBytes > MaxBytes)
        {
            return false;
        }

        if (PictureExtensions.Contains(Path.GetExtension(name ?? string.Empty)))
        {
            return true;
        }

        var mime = (mimeType ?? string.Empty).Split(';')[0].Trim();
        return PictureMimes.Contains(mime);
    }
}
