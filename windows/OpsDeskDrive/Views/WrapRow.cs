using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Foundation;

namespace OpsDeskDrive.Views;

/// <summary>Things side by side, and below each other when the window is small or the text is large.</summary>
public sealed partial class WrapRow : Panel
{
    private const double Gap = 8;

    protected override Size MeasureOverride(Size availableSize) => Place(availableSize.Width, arrange: false);

    protected override Size ArrangeOverride(Size finalSize) => Place(finalSize.Width, arrange: true);

    private Size Place(double width, bool arrange)
    {
        double x = 0, y = 0, rowHeight = 0, widest = 0;
        foreach (var child in Children)
        {
            if (!arrange)
            {
                child.Measure(new Size(width, double.PositiveInfinity));
            }
            var size = child.DesiredSize;
            if (x > 0 && x + size.Width > width)
            {
                (x, y, rowHeight) = (0, y + rowHeight + Gap, 0);
            }
            if (arrange)
            {
                child.Arrange(new Rect(x, y, size.Width, size.Height));
            }
            x += size.Width + Gap;
            rowHeight = Math.Max(rowHeight, size.Height);
            widest = Math.Max(widest, x - Gap);
        }
        // All of the width when placing, so that the row starts at the left.
        return new Size(arrange || double.IsInfinity(width) ? Math.Max(widest, arrange ? width : 0) : Math.Min(widest, width), y + rowHeight);
    }
}
