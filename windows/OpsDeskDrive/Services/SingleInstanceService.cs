using System.Diagnostics;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;

namespace OpsDeskDrive.Services;

public static class SingleInstanceService
{
    private static Mutex? _mutex;
    private static CancellationTokenSource? _listenCts;
    private const string MutexName = @"Local\OpsDeskDrive.SingleInstance.v1";
    private const string PipeName = "OpsDeskDrive.Activation.v1";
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

    /// <summary>Accept item requests forwarded by later launches, on a background thread.</summary>
    public static void ListenForActivation(Action<ActivationRequest> handle)
    {
        _listenCts?.Cancel();
        var cts = new CancellationTokenSource();
        _listenCts = cts;
        _ = Task.Run(async () =>
        {
            while (!cts.IsCancellationRequested)
            {
                try
                {
                    await using var server = new NamedPipeServerStream(
                        PipeName,
                        PipeDirection.In,
                        1,
                        PipeTransmissionMode.Byte,
                        PipeOptions.Asynchronous);
                    await server.WaitForConnectionAsync(cts.Token).ConfigureAwait(false);
                    using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cts.Token);
                    timeout.CancelAfter(TimeSpan.FromSeconds(2));
                    using var reader = new StreamReader(server, Encoding.UTF8, false, 256, leaveOpen: true);
                    var line = await reader.ReadLineAsync(timeout.Token).ConfigureAwait(false);
                    var request = ActivationRequest.ParseMessage(line);
                    if (request.Action != ActivationAction.None)
                    {
                        handle(request);
                    }
                }
                catch (OperationCanceledException)
                {
                    // Timed out waiting for a client, or shutting down.
                }
                catch (Exception)
                {
                    // A client went away; keep listening.
                    await Task.Delay(100, CancellationToken.None).ConfigureAwait(false);
                }
            }
        }, CancellationToken.None);
    }

    /// <summary>Ask the already running copy to show an item. False if it could not be reached.</summary>
    public static bool SendToFirstInstance(ActivationRequest request)
    {
        var message = request.ToMessage();
        if (message is null)
        {
            return false;
        }

        for (var attempt = 0; attempt < 20; attempt++)
        {
            try
            {
                using var client = new NamedPipeClientStream(".", PipeName, PipeDirection.Out);
                client.Connect(100);
                using var writer = new StreamWriter(
                    client,
                    new UTF8Encoding(encoderShouldEmitUTF8Identifier: false),
                    256,
                    leaveOpen: true) { AutoFlush = true };
                writer.WriteLine(message);
                return true;
            }
            catch (TimeoutException)
            {
                Thread.Sleep(50);
            }
            catch (IOException)
            {
                Thread.Sleep(50);
            }
        }
        return false;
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
