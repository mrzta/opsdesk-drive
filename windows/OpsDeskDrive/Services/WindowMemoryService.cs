using System.Runtime.InteropServices;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Graphics;

namespace OpsDeskDrive.Services;

public static class WindowMemoryService
{
    public static void Restore(Window window, AppSettings settings)
    {
        var width = settings.WindowWidth ?? 1180;
        var height = settings.WindowHeight ?? 780;
        if (width < 360 || height < 240)
        {
            width = 1180;
            height = 780;
        }

        try
        {
            window.AppWindow.Resize(new SizeInt32(width, height));
            if (settings.WindowX.HasValue && settings.WindowY.HasValue &&
                IsRectVisible(settings.WindowX.Value, settings.WindowY.Value, width, height))
            {
                window.AppWindow.Move(new PointInt32(settings.WindowX.Value, settings.WindowY.Value));
            }

            if (settings.WindowIsMaximized &&
                window.AppWindow.Presenter is OverlappedPresenter presenter)
            {
                presenter.Maximize();
            }

            if (window.AppWindow.Presenter is OverlappedPresenter sized)
            {
                sized.PreferredMinimumWidth = 820;
                sized.PreferredMinimumHeight = 560;
            }
        }
        catch
        {
            // Keep Windows' default window placement if a saved value cannot be applied.
        }
    }

    public static void Save(Window window, AppSettings settings)
    {
        try
        {
            // While photos fill the whole screen, what was saved before stays.
            var presenter = window.AppWindow.Presenter as OverlappedPresenter;
            if (presenter is not null)
            {
                settings.WindowIsMaximized = presenter.State == OverlappedPresenterState.Maximized;
            }
            if (presenter?.State is OverlappedPresenterState.Restored)
            {
                var position = window.AppWindow.Position;
                var size = window.AppWindow.Size;
                settings.WindowX = position.X;
                settings.WindowY = position.Y;
                settings.WindowWidth = size.Width;
                settings.WindowHeight = size.Height;
            }

            AppSettingsService.Save(settings);
        }
        catch
        {
            // Closing the app must never be blocked by a window-memory write.
        }
    }

    private static bool IsRectVisible(int x, int y, int width, int height)
    {
        var rect = new RectStruct { Left = x, Top = y, Right = x + width, Bottom = y + height };
        var monitor = MonitorFromRect(ref rect, MonitorDefaultToNearest);
        if (monitor == IntPtr.Zero)
        {
            return false;
        }

        var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
        if (!GetMonitorInfo(monitor, ref info))
        {
            return false;
        }

        var work = info.Work;
        return rect.Right > work.Left && rect.Left < work.Right &&
               rect.Bottom > work.Top && rect.Top < work.Bottom;
    }

    private const uint MonitorDefaultToNearest = 2;

    [StructLayout(LayoutKind.Sequential)]
    private struct RectStruct
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct MonitorInfo
    {
        public int Size;
        public RectStruct Monitor;
        public RectStruct Work;
        public uint Flags;
    }

    [DllImport("user32.dll")]
    private static extern IntPtr MonitorFromRect(ref RectStruct rect, uint flags);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool GetMonitorInfo(IntPtr monitor, ref MonitorInfo info);
}
