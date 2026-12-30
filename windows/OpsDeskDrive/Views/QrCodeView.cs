using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpsDesk.Drive.Ffi;
using Windows.Foundation;

namespace OpsDeskDrive.Views;

/// <summary>A QR code for a phone's camera: dark on white in every theme, with the empty margin it needs.</summary>
internal static class QrCodeView
{
    private const int Margin = 4;

    /// <summary>Null if the text is too long for a QR code.</summary>
    public static FrameworkElement? For(string text, double size, string name)
    {
        QrCode code;
        try
        {
            code = DriveFfiMethods.QrCodeFor(text);
        }
        catch (DriveException)
        {
            return null;
        }

        var side = (int)code.Side;
        var dark = new GeometryGroup { FillRule = FillRule.Nonzero };
        for (var y = 0; y < side; y++)
        {
            // One rectangle for each run of dark modules in a row.
            for (var x = 0; x < side; x++)
            {
                var start = x;
                while (x < side && code.Modules[y * side + x] == 1)
                {
                    x++;
                }
                if (x > start)
                {
                    dark.Children.Add(new RectangleGeometry
                    {
                        Rect = new Rect(start + Margin, y + Margin, x - start, 1),
                    });
                }
            }
        }

        var page = new Canvas
        {
            Width = side + 2 * Margin,
            Height = side + 2 * Margin,
            Background = new SolidColorBrush(Colors.White),
        };
        page.Children.Add(new Microsoft.UI.Xaml.Shapes.Path { Data = dark, Fill = new SolidColorBrush(Colors.Black) });
        var view = new Viewbox { Width = size, Height = size, Child = page, HorizontalAlignment = HorizontalAlignment.Left };
        AutomationProperties.SetName(view, name);
        return view;
    }
}
