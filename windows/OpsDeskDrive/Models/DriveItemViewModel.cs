using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Services;
using Windows.UI;

namespace OpsDeskDrive.Models;

/// <summary>
/// UI-facing presentation model for a decrypted node returned by Rust `drive_ffi`.
/// </summary>
public sealed record DriveItemViewModel(
    string NodeId,
    string? ParentId,
    bool IsDir,
    string Name,
    string Path,
    ulong SizeBytes,
    string MimeType,
    ulong Version,
    long UpdatedAtUnix)
{
    /// <summary>Shown in place of the name, such as the whole path while searching.</summary>
    public string? Shown { get; init; }

    public string Title => Shown ?? Name;

    public bool Starred { get; init; }

    public string KindLabel => IsDir
        ? "Folder"
        : Kind switch
        {
            "picture" => "Picture",
            "video" => "Video",
            "music" => "Music",
            "archive" => "Archive",
            "pdf" => "PDF",
            "sheet" => "Sheet",
            "program" => "Program",
            "text" => "Text",
            _ => "File",
        };

    private string Kind => IsDir
        ? "folder"
        : System.IO.Path.GetExtension(Name).ToLowerInvariant() switch
        {
            ".jpg" or ".jpeg" or ".png" or ".gif" or ".webp" or ".heic" or ".svg" or ".bmp" => "picture",
            ".mp4" or ".mov" or ".mkv" or ".avi" or ".webm" => "video",
            ".mp3" or ".wav" or ".flac" or ".m4a" or ".ogg" => "music",
            ".zip" or ".7z" or ".rar" or ".gz" or ".tar" => "archive",
            ".pdf" => "pdf",
            ".xls" or ".xlsx" or ".csv" or ".ods" => "sheet",
            ".doc" or ".docx" or ".odt" or ".txt" or ".md" or ".rtf" => "text",
            ".exe" or ".msi" => "program",
            _ => "other",
        };

    public string IconGlyph => Kind switch
    {
        "folder" => "\uE8D5",
        "picture" => "\uE91B",
        "video" => "\uE714",
        "music" => "\uE8D6",
        "archive" => "\uF012",
        "pdf" => "\uEA90",
        "sheet" => "\uE9F9",
        "program" => "\uECAA",
        _ => "\uE8A5",
    };

    // Brushes belong to the thread that made them, and the list only reads these on the UI thread.
    private static readonly Dictionary<string, SolidColorBrush> IconBrushes = new(StringComparer.Ordinal);

    public SolidColorBrush IconBrush
    {
        get
        {
            var kind = Kind;
            if (!IconBrushes.TryGetValue(kind, out var brush))
            {
                brush = new SolidColorBrush(IconColor(kind));
                IconBrushes[kind] = brush;
            }
            return brush;
        }
    }

    private static Color IconColor(string kind) => kind switch
    {
        "folder" => Color.FromArgb(255, 0x4F, 0x8B, 0xFF),
        "picture" => Color.FromArgb(255, 0xE8, 0x5D, 0x75),
        "video" => Color.FromArgb(255, 0xE0, 0x57, 0x3E),
        "music" => Color.FromArgb(255, 0xB0, 0x6A, 0xE8),
        "archive" => Color.FromArgb(255, 0xC9, 0x8A, 0x1B),
        "pdf" => Color.FromArgb(255, 0xE0, 0x3E, 0x3E),
        "sheet" => Color.FromArgb(255, 0x2E, 0xA0, 0x5E),
        "text" => Color.FromArgb(255, 0x3B, 0x82, 0xD6),
        _ => Color.FromArgb(255, 0x8A, 0x93, 0xA6),
    };

    public string FormattedSize => IsDir ? "\u2014" : PresentationFormat.FormatBytes(SizeBytes);

    public string FormattedUpdatedAt => PresentationFormat.FormatUnixDate(UpdatedAtUnix);
}

public static class Format
{
    /// <summary>In the units File Explorer uses.</summary>
    public static string Size(ulong bytes)
    {
        const double KB = 1024;
        return bytes switch
        {
            >= 1UL << 30 => $"{bytes / (KB * KB * KB):0.##} GB",
            >= 1UL << 20 => $"{bytes / (KB * KB):0.#} MB",
            >= 1UL << 10 => $"{bytes / KB:0} KB",
            _ => $"{bytes} bytes",
        };
    }

    public static string When(long unixSeconds)
    {
        var time = DateTimeOffset.FromUnixTimeSeconds(unixSeconds).LocalDateTime;
        var days = (DateTime.Today - time.Date).Days;
        return days switch
        {
            0 => $"Today, {time:t}",
            1 => $"Yesterday, {time:t}",
            _ => $"{time:d MMM yyyy}",
        };
    }
}

public sealed record UploadSummaryViewModel(
    string NodeId,
    ulong Version,
    uint ChunkCount,
    uint ResumedSkippedChunks,
    ulong SizeBytes,
    string Blake3Hash,
    bool Replaced);
