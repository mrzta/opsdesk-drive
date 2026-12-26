using System.Diagnostics;
using System.Runtime.InteropServices;

namespace OpsDeskDrive.Services;

public static class SingleInstanceService
{
    private static Mutex? _mutex;
    private const string MutexName = @"Local\OpsDeskDrive.SingleInstance.v1";
    private const int SwRestore = 9;

    public static bool Acquire()
    {
        if (_mutex is not null)
        {
            return true;
        }

        _mutex = new Mutex(initiallyOwned: true, MutexName, out var createdNew);
        if (!createdNew)
        {
            _mutex.Dispose();
            _mutex = null;
            return false;
        }
        return true;
    }

    public static void BringFirstInstanceToFront()
    {
        var handle = IntPtr.Zero;
        foreach (var process in Process.GetProcessesByName("OpsDeskDrive"))
        {
            if (process.Id == Environment.ProcessId)
            {
                continue;
            }

            if (process.MainWindowHandle != IntPtr.Zero)
            {
                handle = process.MainWindowHandle;
                break;
            }
        }

        if (handle == IntPtr.Zero)
        {
            handle = FindWindow(null, "OpsDesk Drive");
        }
        if (handle == IntPtr.Zero)
        {
            return;
        }

        if (IsIconic(handle))
        {
            ShowWindow(handle, SwRestore);
        }
        else
        {
            SetForegroundWindow(handle);
        }
        BringWindowToTop(handle);
        SetForegroundWindow(handle);
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr FindWindow(string? className, string windowName);

    [DllImport("user32.dll")]
    private static extern bool IsIconic(IntPtr window);

    [DllImport("user32.dll")]
    private static extern bool ShowWindow(IntPtr window, int command);

    [DllImport("user32.dll")]
    private static extern bool BringWindowToTop(IntPtr window);

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr window);
}
