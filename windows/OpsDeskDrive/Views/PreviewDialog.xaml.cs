using System.Security.Cryptography;
using System.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;

namespace OpsDeskDrive.Views;

public sealed partial class PreviewDialog : ContentDialog
{
    private const int MaxTextDisplayBytes = 2 * 1024 * 1024;
    private const ulong MaxPreviewBytes = 50UL * 1024UL * 1024UL;
    private const uint MaxDecodedDimension = 2048;

    private static readonly HashSet<string> ImageExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".tif", ".tiff", ".ico", ".webp",
    };

    private static readonly HashSet<string> TextExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        ".txt", ".text", ".md", ".markdown", ".rst", ".adoc", ".log", ".csv", ".tsv",
        ".json", ".jsonl", ".ndjson", ".xml", ".xaml", ".html", ".htm", ".xhtml", ".svg",
        ".css", ".scss", ".sass", ".less", ".js", ".mjs", ".cjs", ".jsx", ".ts", ".tsx",
        ".py", ".pyw", ".rb", ".go", ".rs", ".java", ".kt", ".kts", ".c", ".h", ".cc",
        ".cpp", ".cxx", ".hpp", ".hh", ".cs", ".csproj", ".sln", ".fs", ".fsx", ".vb",
        ".php", ".sh", ".bash", ".zsh", ".fish", ".ps1", ".psm1", ".bat", ".cmd", ".sql",
        ".toml", ".yaml", ".yml", ".ini", ".cfg", ".conf", ".properties", ".env", ".gradle",
        ".groovy", ".swift", ".dart", ".lua", ".r", ".pl", ".pm", ".scala", ".ex", ".exs",
        ".erl", ".hs", ".clj", ".cljs", ".vim", ".tex", ".bib", ".proto", ".graphql",
        ".gql", ".dockerfile", ".makefile", ".cmake", ".asm", ".s", ".vue", ".svelte",
        ".razor", ".cshtml",
    };

    private static readonly HashSet<string> ProseExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        ".txt", ".text", ".md", ".markdown", ".rst", ".adoc", ".log", ".csv", ".tsv",
    };

    private static readonly HashSet<string> TextFileNames = new(StringComparer.OrdinalIgnoreCase)
    {
        "readme", "license", "licence", "makefile", "dockerfile", "cmakelists.txt",
        ".gitignore", ".gitattributes", ".editorconfig", ".env",
    };

    private static readonly HashSet<string> SafeImageMimes = new(StringComparer.OrdinalIgnoreCase)
    {
        "image/png", "image/jpeg", "image/gif", "image/bmp", "image/tiff",
        "image/x-icon", "image/vnd.microsoft.icon", "image/webp",
    };

    private static readonly HashSet<string> TextMimes = new(StringComparer.OrdinalIgnoreCase)
    {
        "application/json", "application/xml", "application/javascript",
        "application/x-javascript", "application/x-yaml", "application/yaml",
        "application/toml", "application/sql", "application/x-sh",
        "application/xhtml+xml", "image/svg+xml",
    };

    private readonly DriveVaultService _vault;
    private readonly IReadOnlyList<DriveItemViewModel> _files;
    private int _index;
    private int _loadId;

    private enum PreviewKind
    {
        None,
        Image,
        Text,
    }

    public static async Task OpenAsync(
        DriveVaultService vault,
        IEnumerable<DriveItemViewModel> items,
        string nodeId,
        XamlRoot xamlRoot)
    {
        var dialog = new PreviewDialog(vault, items, nodeId) { XamlRoot = xamlRoot };
        await DialogForm.ShowAsync(dialog);
    }

    private PreviewDialog(
        DriveVaultService vault,
        IEnumerable<DriveItemViewModel> items,
        string nodeId)
    {
        InitializeComponent();
        _vault = vault;
        _files = items.Where(item => !item.IsDir).ToList();
        _index = _files.ToList().FindIndex(item => string.Equals(item.NodeId, nodeId, StringComparison.Ordinal));
        if (_index < 0)
        {
            _index = 0;
        }

        Closed += (_, _) =>
        {
            _loadId++;
            PreviewImage.Source = null;
            PreviewText.Text = string.Empty;
        };
        _ = LoadCurrentAsync();
    }

    private async Task LoadCurrentAsync()
    {
        if (_files.Count == 0 || _index < 0 || _index >= _files.Count)
        {
            UpdateHeader("This file", 0, DateTimeOffset.UtcNow.ToUnixTimeSeconds());
            UpdateNavigation();
            ShowMessage(false, "There is no file to preview.");
            return;
        }

        var request = ++_loadId;
        var file = _files[_index];
        UpdateHeader(SafeDisplayName(file.Name), file.SizeBytes, file.UpdatedAtUnix);
        UpdateNavigation();
        PreviewStatusBar.IsOpen = false;
        ShowMessage(true, "Loading preview...");

        if (file.SizeBytes > MaxPreviewBytes)
        {
            ShowMessage(false, "This file is larger than 50 MB, so it cannot be previewed.");
            return;
        }

        if (Classify(file.Name, file.MimeType) == PreviewKind.None)
        {
            ShowMessage(false, "Preview is not available for this file type.");
            return;
        }

        try
        {
            var preview = await _vault.PreviewFileAsync(file.NodeId);
            if (request != _loadId)
            {
                CryptographicOperations.ZeroMemory(preview.Data);
                return;
            }

            FileNameText.Text = SafeDisplayName(preview.Name);
            FileInfoText.Text = FormatInfo(preview.SizeBytes, preview.UpdatedAtUnix);
            var kind = Classify(preview.Name, preview.MimeType);
            try
            {
                switch (kind)
                {
                    case PreviewKind.Image:
                        await ShowImageAsync(preview.Data, request);
                        break;
                    case PreviewKind.Text:
                        ShowText(preview.Data, preview.Name);
                        break;
                    default:
                        ShowMessage(false, "Preview is not available for this file type.");
                        break;
                }
            }
            finally
            {
                CryptographicOperations.ZeroMemory(preview.Data);
            }
        }
        catch (Exception ex)
        {
            if (request != _loadId)
            {
                return;
            }
            ShowMessage(false, DescribeError(ex));
        }
    }

    private async Task ShowImageAsync(byte[] data, int request)
    {
        try
        {
            using var stream = new InMemoryRandomAccessStream();
            using (var writer = new DataWriter(stream.GetOutputStreamAt(0)))
            {
                writer.WriteBytes(data);
                await writer.StoreAsync();
                await writer.FlushAsync();
                writer.DetachStream();
            }
            if (request != _loadId)
            {
                return;
            }

            stream.Seek(0);
            var decoder = await BitmapDecoder.CreateAsync(stream);
            if (request != _loadId)
            {
                return;
            }
            if (decoder.PixelWidth == 0 || decoder.PixelHeight == 0 ||
                decoder.PixelWidth > 16000 || decoder.PixelHeight > 16000 ||
                (ulong)decoder.PixelWidth * decoder.PixelHeight > 48_000_000UL)
            {
                ShowMessage(false, "This image is too large to display safely.");
                return;
            }

            stream.Seek(0);
            var bitmap = new BitmapImage();
            if (decoder.PixelWidth >= decoder.PixelHeight && decoder.PixelWidth > MaxDecodedDimension)
            {
                bitmap.DecodePixelWidth = (int)MaxDecodedDimension;
            }
            else if (decoder.PixelHeight > MaxDecodedDimension)
            {
                bitmap.DecodePixelHeight = (int)MaxDecodedDimension;
            }

            await bitmap.SetSourceAsync(stream);
            if (request != _loadId)
            {
                return;
            }
            PreviewImage.Source = bitmap;
            PreviewImage.Visibility = Visibility.Visible;
            TextScroller.Visibility = Visibility.Collapsed;
            MessagePanel.Visibility = Visibility.Collapsed;
        }
        catch
        {
            if (request == _loadId)
            {
                ShowMessage(false, "This image could not be opened.");
            }
        }
    }

    private void ShowText(byte[] data, string fileName)
    {
        var length = Math.Min(data.Length, MaxTextDisplayBytes);
        var truncated = length < data.Length;
        if (LooksBinary(data, length))
        {
            ShowMessage(false, "This file does not appear to be text, so it was not shown.");
            return;
        }

        PreviewText.Text = DecodeText(data, length);
        PreviewText.TextWrapping = IsProse(fileName) ? TextWrapping.Wrap : TextWrapping.NoWrap;
        PreviewImage.Source = null;
        PreviewImage.Visibility = Visibility.Collapsed;
        MessagePanel.Visibility = Visibility.Collapsed;
        TextScroller.Visibility = Visibility.Visible;

        if (IsActiveSource(fileName))
        {
            PreviewStatusBar.Severity = InfoBarSeverity.Informational;
            PreviewStatusBar.Title = "Shown as text only";
            PreviewStatusBar.Message = "This kind of file is never run or rendered.";
            PreviewStatusBar.IsOpen = true;
        }
        else if (truncated)
        {
            PreviewStatusBar.Severity = InfoBarSeverity.Informational;
            PreviewStatusBar.Title = "Large text file";
            PreviewStatusBar.Message = "Showing only the beginning of this file.";
            PreviewStatusBar.IsOpen = true;
        }
    }

    private void ShowMessage(bool loading, string message)
    {
        PreviewImage.Source = null;
        PreviewImage.Visibility = Visibility.Collapsed;
        PreviewText.Text = string.Empty;
        TextScroller.Visibility = Visibility.Collapsed;
        MessagePanel.Visibility = Visibility.Visible;
        BusyRing.IsActive = loading;
        BusyRing.Visibility = loading ? Visibility.Visible : Visibility.Collapsed;
        MessageIcon.Visibility = loading ? Visibility.Collapsed : Visibility.Visible;
        MessageText.Text = message;
    }

    private void UpdateHeader(string name, ulong sizeBytes, long updatedAtUnix)
    {
        FileNameText.Text = name;
        FileInfoText.Text = FormatInfo(sizeBytes, updatedAtUnix);
    }

    private void UpdateNavigation()
    {
        PreviousButton.IsEnabled = _index > 0;
        NextButton.IsEnabled = _index < _files.Count - 1;
        PositionText.Text = _files.Count == 0
            ? string.Empty
            : $"{_index + 1} of {_files.Count}";
    }

    private void OnPreviousClick(object sender, RoutedEventArgs e)
    {
        if (_index <= 0)
        {
            return;
        }
        _index--;
        _ = LoadCurrentAsync();
    }

    private void OnNextClick(object sender, RoutedEventArgs e)
    {
        if (_index >= _files.Count - 1)
        {
            return;
        }
        _index++;
        _ = LoadCurrentAsync();
    }

    private static PreviewKind Classify(string name, string mimeType)
    {
        var fileName = name ?? string.Empty;
        var extension = Path.GetExtension(fileName);
        if (ImageExtensions.Contains(extension))
        {
            return PreviewKind.Image;
        }
        if (TextExtensions.Contains(extension) || TextFileNames.Contains(fileName))
        {
            return PreviewKind.Text;
        }

        var mime = (mimeType ?? string.Empty).Split(';')[0].Trim().ToLowerInvariant();
        if (mime == "image/svg+xml")
        {
            return PreviewKind.Text;
        }
        if (mime.StartsWith("image/", StringComparison.Ordinal))
        {
            return SafeImageMimes.Contains(mime) ? PreviewKind.Image : PreviewKind.None;
        }
        if (mime.StartsWith("text/", StringComparison.Ordinal) || TextMimes.Contains(mime))
        {
            return PreviewKind.Text;
        }
        return PreviewKind.None;
    }

    private static bool IsProse(string fileName) =>
        ProseExtensions.Contains(Path.GetExtension(fileName ?? string.Empty));

    private static bool IsActiveSource(string fileName)
    {
        var extension = Path.GetExtension(fileName ?? string.Empty);
        return extension.Equals(".html", StringComparison.OrdinalIgnoreCase) ||
            extension.Equals(".htm", StringComparison.OrdinalIgnoreCase) ||
            extension.Equals(".xhtml", StringComparison.OrdinalIgnoreCase) ||
            extension.Equals(".svg", StringComparison.OrdinalIgnoreCase);
    }

    private static bool LooksBinary(byte[] data, int length)
    {
        var hasUnicodeBom =
            (length >= 2 && data[0] == 0xFF && data[1] == 0xFE) ||
            (length >= 2 && data[0] == 0xFE && data[1] == 0xFF) ||
            (length >= 4 && data[0] == 0xFF && data[1] == 0xFE && data[2] == 0 && data[3] == 0);
        if (hasUnicodeBom)
        {
            return false;
        }

        var check = Math.Min(length, 8192);
        for (var i = 0; i < check; i++)
        {
            if (data[i] == 0)
            {
                return true;
            }
        }
        return false;
    }

    private static string DecodeText(byte[] data, int length)
    {
        if (length >= 4 && data[0] == 0xFF && data[1] == 0xFE && data[2] == 0 && data[3] == 0)
        {
            return new UTF32Encoding(bigEndian: false, byteOrderMark: true)
                .GetString(data, 4, length - 4);
        }
        if (length >= 2 && data[0] == 0xFF && data[1] == 0xFE)
        {
            return Encoding.Unicode.GetString(data, 2, length - 2);
        }
        if (length >= 2 && data[0] == 0xFE && data[1] == 0xFF)
        {
            return Encoding.BigEndianUnicode.GetString(data, 2, length - 2);
        }
        if (length >= 3 && data[0] == 0xEF && data[1] == 0xBB && data[2] == 0xBF)
        {
            return Encoding.UTF8.GetString(data, 3, length - 3);
        }
        return Encoding.UTF8.GetString(data, 0, length);
    }

    private static string SafeDisplayName(string name)
    {
        if (string.IsNullOrWhiteSpace(name) ||
            name.StartsWith("[UNREADABLE]", StringComparison.Ordinal))
        {
            return "This file";
        }
        const string unverifiedPrefix = "[UNVERIFIED] ";
        return name.StartsWith(unverifiedPrefix, StringComparison.Ordinal)
            ? name[unverifiedPrefix.Length..]
            : name;
    }

    private static string FormatInfo(ulong sizeBytes, long updatedAtUnix) =>
        $"{FormatBytes(sizeBytes)}  ·  {DateTimeOffset.FromUnixTimeSeconds(updatedAtUnix).ToLocalTime():yyyy-MM-dd HH:mm}";

    private static string FormatBytes(ulong bytes)
    {
        const double KiB = 1024.0;
        const double MiB = KiB * 1024.0;
        const double GiB = MiB * 1024.0;

        return bytes switch
        {
            >= (ulong)GiB => $"{bytes / GiB:F2} GiB",
            >= (ulong)MiB => $"{bytes / MiB:F2} MiB",
            >= (ulong)KiB => $"{bytes / KiB:F1} KiB",
            _ => $"{bytes} B",
        };
    }

    private static string DescribeError(Exception ex) => ex switch
    {
        DriveException.Unauthorized => "Your session has expired. Sign in again to preview files.",
        DriveException.NotFound => "This file could not be found. It may have been deleted.",
        DriveException.Crypto => "This file could not be opened safely, so it was not shown.",
        DriveException.Integrity => "This file could not be verified, so it was not shown.",
        DriveException.Network => "Could not reach the server. Check your connection and try again.",
        DriveException.Server => "The server could not provide this file right now.",
        DriveException.Io => "This file could not be read.",
        DriveException.KeystoreAlreadyExists => "This vault cannot be opened right now.",
        DriveException.InvalidArgument e when
            e.message.Contains("50 MB", StringComparison.OrdinalIgnoreCase) =>
            "This file is larger than 50 MB, so it cannot be previewed.",
        DriveException.InvalidArgument => "This file cannot be previewed.",
        _ => "This file could not be previewed.",
    };
}
