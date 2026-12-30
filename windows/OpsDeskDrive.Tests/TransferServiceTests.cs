using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class TransferServiceTests
{
    private static TransferUploadRequest Upload(string name) =>
        new($@"C:\Files\{name}", name, string.Empty, null, Resume: true);

    private static TransferService CreateService(
        UploadTransferOperation upload,
        DownloadTransferOperation? download = null,
        Func<Exception, string>? formatError = null)
    {
        DownloadTransferOperation downloadOperation =
            download ?? ((_, _, _) => Task.CompletedTask);
        Func<Exception, string> formatOperation = formatError ?? (ex => ex.Message);
        return new TransferService(
            action => action(),
            upload,
            downloadOperation,
            formatOperation,
            _ => false);
    }

    private static async Task WaitUntilAsync(Func<bool> condition)
    {
        var deadline = DateTime.UtcNow.AddSeconds(5);
        while (!condition())
        {
            if (DateTime.UtcNow > deadline)
            {
                throw new TimeoutException("The transfer did not reach the expected state.");
            }
            await Task.Delay(10);
        }
    }

    [Fact]
    public async Task RunsAtMostFourTransfersAtOnce()
    {
        var gate = new object();
        var releases = new Dictionary<string, TaskCompletionSource>(StringComparer.Ordinal);
        var started = new List<string>();
        var active = 0;
        var maxActive = 0;

        async Task<bool> Upload(
            TransferUploadRequest request,
            Action<ulong, ulong> progress,
            CancellationToken cancellationToken)
        {
            var release = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            lock (gate)
            {
                active++;
                maxActive = Math.Max(maxActive, active);
                started.Add(request.FileName);
                releases[request.FileName] = release;
            }
            progress(10, 100);
            try
            {
                await release.Task.WaitAsync(cancellationToken);
            }
            finally
            {
                lock (gate)
                {
                    active--;
                }
            }
            return false;
        }

        var service = CreateService(Upload);
        var items = new[]
        {
            service.EnqueueUpload(TransferServiceTests.Upload("a.bin")),
            service.EnqueueUpload(TransferServiceTests.Upload("b.bin")),
            service.EnqueueUpload(TransferServiceTests.Upload("c.bin")),
            service.EnqueueUpload(TransferServiceTests.Upload("d.bin")),
            service.EnqueueUpload(TransferServiceTests.Upload("e.bin")),
            service.EnqueueUpload(TransferServiceTests.Upload("f.bin")),
        };

        await WaitUntilAsync(() => { lock (gate) { return started.Count == 4 && active == 4; } });
        Assert.Equal(4, maxActive);
        Assert.All(items[..4], item => Assert.Equal(TransferState.Running, item.State));
        Assert.All(items[4..], item => Assert.Equal(TransferState.Queued, item.State));

        string first;
        lock (gate)
        {
            first = started[0];
            releases[first].SetResult();
        }
        await WaitUntilAsync(() => { lock (gate) { return started.Count == 5; } });
        await WaitUntilAsync(() => items.Count(item => item.State == TransferState.Completed) == 1);
        Assert.Equal(4, maxActive);

        string[] remaining;
        lock (gate)
        {
            remaining = started.Skip(1).ToArray();
            releases[started[1]].SetResult();
        }
        await WaitUntilAsync(() => { lock (gate) { return started.Count == 6; } });
        lock (gate)
        {
            foreach (var release in releases.Values)
            {
                release.TrySetResult();
            }
        }
        await WaitUntilAsync(() => items.All(item => item.State == TransferState.Completed));
        Assert.Equal(4, maxActive);
        Assert.Contains("e.bin", remaining);
    }

    [Fact]
    public async Task CancelRunningTransferMarksItCanceledAndRetryable()
    {
        var started = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);

        async Task<bool> Upload(
            TransferUploadRequest request,
            Action<ulong, ulong> progress,
            CancellationToken cancellationToken)
        {
            progress(0, 100);
            started.TrySetResult();
            await Task.Delay(Timeout.InfiniteTimeSpan, cancellationToken);
            return false;
        }

        var service = CreateService(Upload);
        var item = service.EnqueueUpload(TransferServiceTests.Upload("slow.bin"));
        await started.Task.WaitAsync(TimeSpan.FromSeconds(5));

        service.Cancel(item);

        await WaitUntilAsync(() => item.State == TransferState.Canceled);
        Assert.False(item.CanCancel);
        Assert.True(item.CanRetry);
        Assert.Equal("Canceled", item.DetailText);
    }

    [Fact]
    public async Task RetryRerunsAFailedTransfer()
    {
        var attempts = 0;

        Task<bool> Upload(
            TransferUploadRequest request,
            Action<ulong, ulong> progress,
            CancellationToken cancellationToken)
        {
            attempts++;
            if (attempts == 1)
            {
                throw new InvalidOperationException("The folder could not be written.");
            }
            progress(50, 100);
            progress(100, 100);
            return Task.FromResult(true);
        }

        var service = CreateService(Upload);
        var item = service.EnqueueUpload(TransferServiceTests.Upload("report.pdf"));

        await WaitUntilAsync(() => item.State == TransferState.Failed);
        Assert.Equal("The folder could not be written.", item.ErrorMessage);
        Assert.True(item.CanRetry);

        Assert.True(service.Retry(item));
        await WaitUntilAsync(() => item.State == TransferState.Completed);
        Assert.Equal(2, attempts);
        Assert.Equal(100.0, item.Progress);
        Assert.False(item.CanRetry);
        // Whoever uploads a second invoice.pdf hears what became of the first.
        Assert.Contains("replaced the file of that name", item.DetailText);
    }

    [Fact]
    public async Task ClearFinishedKeepsActiveAndStopAllCancelsEverything()
    {
        async Task<bool> Upload(
            TransferUploadRequest request,
            Action<ulong, ulong> progress,
            CancellationToken cancellationToken)
        {
            if (request.FileName == "done.bin")
            {
                progress(100, 100);
                return false;
            }
            progress(0, 100);
            await Task.Delay(Timeout.InfiniteTimeSpan, cancellationToken);
            return false;
        }

        var service = CreateService(Upload);
        var done = service.EnqueueUpload(TransferServiceTests.Upload("done.bin"));
        await WaitUntilAsync(() => done.State == TransferState.Completed);

        var first = service.EnqueueUpload(TransferServiceTests.Upload("first.bin"));
        var second = service.EnqueueUpload(TransferServiceTests.Upload("second.bin"));
        var third = service.EnqueueUpload(TransferServiceTests.Upload("third.bin"));
        var fourth = service.EnqueueUpload(TransferServiceTests.Upload("fourth.bin"));
        var fifth = service.EnqueueUpload(TransferServiceTests.Upload("fifth.bin"));
        await WaitUntilAsync(() => first.State == TransferState.Running && second.State == TransferState.Running);
        Assert.Equal(TransferState.Queued, fifth.State);

        service.ClearFinished();
        Assert.DoesNotContain(done, service.Items);
        Assert.Equal(5, service.Items.Count);

        await service.StopAllAsync(clear: true);
        Assert.Empty(service.Items);
        Assert.Equal(TransferState.Canceled, first.State);
        Assert.Equal(TransferState.Canceled, second.State);
        Assert.Equal(TransferState.Canceled, third.State);
        Assert.Equal(TransferState.Canceled, fourth.State);
        Assert.Equal(TransferState.Canceled, fifth.State);

        var after = service.EnqueueUpload(TransferServiceTests.Upload("done.bin"));
        await WaitUntilAsync(() => after.State == TransferState.Completed);
    }
}
