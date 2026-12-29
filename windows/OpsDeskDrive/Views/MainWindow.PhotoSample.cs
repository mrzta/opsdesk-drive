using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;

namespace OpsDeskDrive;

/// <summary>Photos of nowhere, for the pictures the build takes of the app.</summary>
public sealed partial class MainWindow
{
    private void ShowSamplePhotos(string name)
    {
        var pictures = new Dictionary<int, ImageSource>();
        _photoPreviews!.Sample = photo =>
        {
            var kind = (int)photo.SizeBytes % 24;
            return pictures.TryGetValue(kind, out var known) ? known : pictures[kind] = Landscape(kind);
        };
        var today = DateTime.Today;
        var photos = new List<NodeSummary>();
        var random = new Random(4);
        foreach (var (back, count) in new[] { (0, 5), (1, 9), (3, 12), (9, 7), (24, 15), (41, 22), (77, 10), (120, 30), (365, 6), (520, 40), (1096, 4), (1400, 60), (2100, 45) })
        {
            // The same day in an earlier year, whatever leap years there were.
            var day = back is 365 or 1096 ? today.AddYears(-back / 365) : today.AddDays(-back);
            for (var n = 0; n < count; n++)
            {
                var at = day.AddHours(9).AddMinutes(n * 11);
                var seconds = (long)(DateTime.SpecifyKind(at, DateTimeKind.Utc) - DateTime.UnixEpoch).TotalSeconds;
                var video = random.Next(9) == 0;
                var file = $"{(video ? "VID" : "IMG")}_{at:yyyyMMdd_HHmmss}.{(video ? "mp4" : "jpg")}";
                string[] albums = back switch { 24 or 41 => ["Holiday in Italy"], 120 => ["Garden"], 520 => ["Family"], _ => [] };
                photos.Add(new(
                    $"p{photos.Count}", null, false, file, "/Camera/" + file, (ulong)(3_100_000 + random.Next(24)),
                    video ? "video/mp4" : "image/jpeg", 1, seconds, seconds, seconds, seconds, random.Next(12) == 0, albums, $"c{photos.Count}"));
            }
        }
        PhotosPageControl.ShowSample(photos, albums: name == "albums", small: name == "photos-small");
        if (name == "photo")
        {
            PhotoViewerControl.ShowSample(photos, photos[2]);
        }
    }

    private static WriteableBitmap Landscape(int kind)
    {
        const int width = 240, height = 180;
        var picture = new WriteableBitmap(width, height);
        var pixels = new byte[width * height * 4];
        var hue = kind * 47 % 360;
        for (var y = 0; y < height; y++)
        {
            for (var x = 0; x < width; x++)
            {
                var layer = 0;
                for (var hill = 1; hill <= 4; hill++)
                {
                    if (y > height * (0.36 + 0.13 * hill) + Math.Sin(x / (17.0 + 7 * hill) + kind) * 9)
                    {
                        layer = hill;
                    }
                }
                var sun = Math.Pow(x - 40 - kind * 7, 2) + Math.Pow(y - 45, 2) < 200;
                var (h, light) = layer > 0 ? (hue + 150 + 14 * layer, 0.56 - 0.1 * layer) : sun ? (hue + 40, 0.93) : (hue + y / 5.0, 0.6 + 0.25 * y / height);
                double Part(double n)
                {
                    var k = (n + h / 30) % 12;
                    return light - 0.5 * Math.Min(light, 1 - light) * Math.Max(-1, Math.Min(Math.Min(k - 3, 9 - k), 1));
                }
                var at = (y * width + x) * 4;
                (pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]) = ((byte)(255 * Part(4)), (byte)(255 * Part(8)), (byte)(255 * Part(0)), 255);
            }
        }
        using var stream = picture.PixelBuffer.AsStream();
        stream.Write(pixels);
        picture.Invalidate();
        return picture;
    }
}
