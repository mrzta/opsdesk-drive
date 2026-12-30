using System.Globalization;
using System.Text.RegularExpressions;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>The photos of one day, the newest first.</summary>
internal sealed record PhotoDay(DateOnly Date, IReadOnlyList<NodeSummary> Photos);

/// <summary>Photos of this day in an earlier year.</summary>
internal sealed record PhotoMemory(int Years, IReadOnlyList<NodeSummary> Photos)
{
    public string Title => Years == 1 ? "1 year ago" : $"{Years} years ago";

    public NodeSummary Cover => PhotoTimeline.CoverOf(Photos);
}

/// <summary>
/// Photos that belong together. One that people made is a name in the photos' own sealed details; the
/// others the app finds by itself.
/// </summary>
internal sealed record PhotoAlbum(string Name, bool Own, IReadOnlyList<NodeSummary> Photos)
{
    public NodeSummary Cover => PhotoTimeline.CoverOf(Photos);
}

/// <summary>Puts the photos and videos of the drive in order. The Android app does the same.</summary>
internal static partial class PhotoTimeline
{
    [GeneratedRegex(@"^(IMG|VID)-\d{8}-WA\d+", RegexOptions.IgnoreCase)]
    private static partial Regex WhatsApp();

    public static bool IsVideo(NodeSummary node) => node.MimeType.StartsWith("video/", StringComparison.Ordinal);

    /// <summary>A photo is there at once, while a video may first have to be opened.</summary>
    public static NodeSummary CoverOf(IReadOnlyList<NodeSummary> photos) =>
        photos.FirstOrDefault(photo => !IsVideo(photo)) ?? photos[0];

    /// <summary>An SVG is a drawing, and could hold scripts.</summary>
    public static bool Belongs(NodeSummary node) =>
        !node.IsDir && node.MimeType != "image/svg+xml" &&
        (IsVideo(node) || node.MimeType.StartsWith("image/", StringComparison.Ordinal));

    /// <summary>On the clock of the place where it was taken, which is how it was noted.</summary>
    public static DateTime? Taken(NodeSummary node) =>
        node.DatedAt is long seconds && seconds is > -62_000_000_000 and < 250_000_000_000
            ? DateTime.UnixEpoch.AddSeconds(seconds)
            : null;

    /// <summary>When the photo was taken. If nothing says when, the day it came into the drive.</summary>
    public static DateOnly DayOf(NodeSummary node, DateOnly today)
    {
        // A clock that was wrong is no reason to show a picture above all others for years.
        if (Taken(node) is DateTime taken && DateOnly.FromDateTime(taken) <= today.AddDays(1))
        {
            return DateOnly.FromDateTime(taken);
        }
        return DateOnly.FromDateTime(DateTimeOffset.FromUnixTimeSeconds(node.AddedAt).LocalDateTime);
    }

    /// <summary>By day, the newest first.</summary>
    public static IReadOnlyList<PhotoDay> Days(IEnumerable<NodeSummary> photos, DateOnly today) =>
        photos
            .GroupBy(photo => DayOf(photo, today))
            .OrderByDescending(day => day.Key)
            .Select(day => new PhotoDay(day.Key, day
                // Those that do not say when come after the others of their day.
                .OrderByDescending(photo => photo.DatedAt ?? long.MinValue)
                .ThenByDescending(photo => photo.Name, StringComparer.Ordinal)
                .ThenBy(photo => photo.NodeId, StringComparer.Ordinal)
                .ToList()))
            .ToList();

    public static IReadOnlyList<PhotoMemory> Memories(IEnumerable<PhotoDay> days, DateOnly today) =>
        days
            .Where(day => day.Date.Year < today.Year && day.Date.Month == today.Month && day.Date.Day == today.Day)
            .Select(day => new PhotoMemory(
                today.Year - day.Date.Year, day.Photos.Where(photo => photo.DatedAt is not null).ToList()))
            .Where(memory => memory.Photos.Count > 0)
            .ToList();

    /// <summary>Those that the app finds by itself come first, then the person's own by name.</summary>
    public static IReadOnlyList<PhotoAlbum> Albums(IEnumerable<PhotoDay> days)
    {
        var photos = days.SelectMany(day => day.Photos).ToList();
        PhotoAlbum Found(string name, Func<NodeSummary, bool> belongs) => new(name, false, photos.Where(belongs).ToList());
        PhotoAlbum[] found =
        [
            Found("Starred", photo => photo.Starred),
            Found("Videos", IsVideo),
            Found("Screenshots", photo => photo.Name.StartsWith("Screenshot", StringComparison.OrdinalIgnoreCase)),
            Found("WhatsApp", photo => WhatsApp().IsMatch(photo.Name)),
        ];
        var own = photos
            .SelectMany(photo => photo.Albums.Select(album => (album, photo)))
            .GroupBy(entry => entry.album, entry => entry.photo, StringComparer.Ordinal)
            .OrderBy(album => album.Key, StringComparer.CurrentCultureIgnoreCase)
            .Select(album => new PhotoAlbum(album.Key, true, album.ToList()));
        return found.Where(album => album.Photos.Count > 0).Concat(own).ToList();
    }

    /// <summary>Whether its name or one of its albums has these words in it.</summary>
    public static bool Matches(NodeSummary photo, string words) =>
        photo.Name.Contains(words, StringComparison.CurrentCultureIgnoreCase) ||
        photo.Albums.Any(album => album.Contains(words, StringComparison.CurrentCultureIgnoreCase));

    public static string MonthTitle(DateOnly date, DateOnly today) =>
        date.ToString(date.Year == today.Year ? "MMMM" : "MMMM yyyy", CultureInfo.CurrentCulture);

    public static string DayTitle(DateOnly date, DateOnly today)
    {
        if (date == today)
        {
            return "Today";
        }
        return date == today.AddDays(-1)
            ? "Yesterday"
            : date.ToString(date.Year == today.Year ? "ddd, d MMM" : "ddd, d MMM yyyy", CultureInfo.CurrentCulture);
    }

    /// <summary>Such as "ƒ/1.8 · 1/240 s · 5.4 mm · ISO 200".</summary>
    public static string Settings(PhotoDetails photo)
    {
        var parts = new List<string>();
        if (photo.Aperture is double aperture)
        {
            parts.Add($"ƒ/{aperture:0.0}");
        }
        if (photo.Exposure is double exposure and > 0)
        {
            parts.Add(exposure >= 0.5 ? $"{exposure:0.#} s" : $"1/{Math.Round(1 / exposure):0} s");
        }
        if (photo.FocalLength is double length)
        {
            parts.Add($"{length:0.#} mm");
        }
        if (photo.Iso is uint iso)
        {
            parts.Add($"ISO {iso}");
        }
        return string.Join(" · ", parts);
    }
}
