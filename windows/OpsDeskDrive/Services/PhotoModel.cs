using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.ML.OnnxRuntime;
using OpsDesk.Drive.Ffi;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;

namespace OpsDeskDrive.Services;

/// <summary>What the recognition model needs to know about a photo.</summary>
internal sealed record OpenedPhoto(float[] Numbers, PhotoPlace? Place);

/// <summary>
/// Runs the recognition model on this PC. Its two halves turn a picture and words into lists of numbers
/// that are close to each other when the words describe the picture.
/// </summary>
public sealed class PhotoModel : IDisposable
{
    private const int Side = 224;
    private const int WordsLength = 64;
    /// <summary>Large enough to be made smaller again in exactly the way the model was trained with.</summary>
    private const uint OpenedSide = 448;
    private const uint LongestSide = 30_000;

    private readonly string _folder;
    private readonly Lock _gate = new();
    private InferenceSession? _pictures;
    private InferenceSession? _words;
    private PhotoWords? _pieces;

    public PhotoModel(string folder)
    {
        _folder = folder;
    }

    public bool IsThere => DriveFfiMethods.HasPhotoModel(_folder);

    public float[] Look(float[] numbers)
    {
        lock (_gate)
        {
            // Beside what the person is doing, so it only gets a part of the processor.
            _pictures ??= Open("pictures.onnx", Math.Max(1, Environment.ProcessorCount / 4));
            return Run(_pictures, numbers, [1, 3, Side, Side]);
        }
    }

    public float[] Understand(string words)
    {
        lock (_gate)
        {
            // The person is waiting for this one.
            _words ??= Open("words.onnx", Math.Max(1, Environment.ProcessorCount / 2));
            _pieces ??= PhotoWords.Open(Path.Combine(_folder, "pieces.bin"));
            return Run(_words, _pieces.Numbers(words), [1, WordsLength]);
        }
    }

    /// <summary>Gives the memory back. The next use opens the files again.</summary>
    public void Rest()
    {
        lock (_gate)
        {
            _pictures?.Dispose();
            _words?.Dispose();
            _pieces?.Dispose();
            (_pictures, _words, _pieces) = (null, null, null);
        }
    }

    public void Dispose() => Rest();

    private InferenceSession Open(string name, int threads)
    {
        // It must not tell anyone how it is used.
        OrtEnv.Instance().DisableTelemetryEvents();
        using var options = new SessionOptions { IntraOpNumThreads = threads };
        // Waiting threads would otherwise keep the processor busy between two photos.
        options.AddSessionConfigEntry("session.intra_op.allow_spinning", "0");
        return new InferenceSession(Path.Combine(_folder, name), options);
    }

    private static float[] Run<T>(InferenceSession session, T[] numbers, long[] shape) where T : unmanaged
    {
        using var input = OrtValue.CreateTensorValueFromMemory(numbers, shape);
        using var options = new RunOptions();
        using var output = session.Run(
            options, new Dictionary<string, OrtValue> { [session.InputNames[0]] = input }, session.OutputNames);
        return output[0].GetTensorDataAsSpan<float>().ToArray();
    }

    /// <exception cref="InvalidOperationException">It is not a picture that this PC can open.</exception>
    internal static async Task<OpenedPhoto> OpenAsync(byte[] file)
    {
        try
        {
            using var stream = new InMemoryRandomAccessStream();
            await stream.WriteAsync(file.AsBuffer());
            stream.Seek(0);
            var decoder = await BitmapDecoder.CreateAsync(stream);
            uint width = decoder.PixelWidth, height = decoder.PixelHeight;
            if (width is 0 or > LongestSide || height is 0 or > LongestSide)
            {
                throw new InvalidOperationException("This picture has an unusual size.");
            }
            var transform = new BitmapTransform();
            var shortest = Math.Min(width, height);
            if (shortest > OpenedSide)
            {
                width = (uint)((ulong)width * OpenedSide / shortest);
                height = (uint)((ulong)height * OpenedSide / shortest);
                transform.ScaledWidth = width;
                transform.ScaledHeight = height;
                transform.InterpolationMode = BitmapInterpolationMode.Fant;
            }
            var pixels = await decoder.GetPixelDataAsync(
                BitmapPixelFormat.Rgba8,
                BitmapAlphaMode.Ignore,
                transform,
                ExifOrientationMode.RespectExifOrientation,
                ColorManagementMode.ColorManageToSRgb);
            // The size is of the picture as it was stored, and the pixels are the right way up already.
            var turned = decoder.OrientedPixelWidth != decoder.PixelWidth;
            var numbers = DriveFfiMethods.PhotoNumbers(
                pixels.DetachPixelData(), turned ? height : width, turned ? width : height);
            return new OpenedPhoto(numbers, await PlaceOfAsync(decoder));
        }
        catch (Exception ex) when (ex is not InvalidOperationException)
        {
            throw new InvalidOperationException("This picture cannot be opened here.", ex);
        }
    }

    private static async Task<PhotoPlace?> PlaceOfAsync(BitmapDecoder decoder)
    {
        const string Latitude = "System.GPS.LatitudeDecimal", Longitude = "System.GPS.LongitudeDecimal";
        try
        {
            var found = await decoder.BitmapProperties.GetPropertiesAsync([Latitude, Longitude]);
            return found.TryGetValue(Latitude, out var latitude) && latitude.Value is double y
                && found.TryGetValue(Longitude, out var longitude) && longitude.Value is double x
                ? new PhotoPlace((float)y, (float)x)
                : null;
        }
        catch (Exception)
        {
            // Many kinds of pictures cannot say.
            return null;
        }
    }
}
