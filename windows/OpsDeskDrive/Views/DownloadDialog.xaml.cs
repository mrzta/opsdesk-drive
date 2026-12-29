using System.Collections.ObjectModel;
using System.Diagnostics;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Windows.Storage.Pickers;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record DownloadFailureRow(string RelativePath, string Reason);

/// <summary>
/// Saves files and folders to a place the user chooses, with progress and a list of anything
/// that could not be saved. Closing it while it runs stops after the current file.
/// </summary>
public sealed partial class DownloadDialog : ContentDialog
{
    private readonly DriveVaultService _vault;
    private readonly IReadOnlyList<FolderDownloadItem> _plan;
    private readonly string _destination;
    private readonly ObservableCollection<DownloadFailureRow> _failures = new();
    private readonly CancellationTokenSource _cancellation = new();
    private readonly int _fileCount;
    private readonly int _folderCount;
    private readonly Stopwatch _elapsed = Stopwatch.StartNew();
    private bool _running = true;

    public bool SessionExpired { get; private set; }

    public static async Task StartAsync(
        WindowId windowId,
        XamlRoot xamlRoot,
        DriveVaultService vault,
        IReadOnlyList<DriveItemViewModel> all,
        IReadOnlyList<DriveItemViewModel> selected,
        Action sessionEnded)
    {
        if (selected.Count == 0)
        {
            return;
        }
        if (!vault.IsConnected)
        {
            await ShowProblemAsync(xamlRoot, "Not signed in", "Sign in before downloading files.");
            return;
        }

        var allNodes = all.Select(ToNode).ToList();
        var selectedNodes = selected.Select(ToNode).ToList();
        IReadOnlyList<FolderDownloadItem> plan;
        try
        {
            plan = FolderDownloadService.BuildPlan(allNodes, selectedNodes);
        }
        catch (Exception ex)
        {
            await ShowProblemAsync(xamlRoot, "Could not prepare the download", ErrorText.FormatError(ex));
            return;
        }
        if (plan.Count == 0)
        {
            return;
        }

        string destination;
        if (selected.Count == 1 && !selected[0].IsDir)
        {
            string? path;
            try
            {
                var suggested = FolderDownloadService.SafeName(selected[0].Name);
                var picker = new FileSavePicker(windowId) { SuggestedFileName = suggested };
                var extension = Path.GetExtension(suggested);
                if (!string.IsNullOrEmpty(extension))
                {
                    picker.FileTypeChoices.Add(
                        $"{extension.TrimStart('.').ToUpperInvariant()} File",
                        new List<string> { extension });
                }
                else
                {
                    picker.FileTypeChoices.Add("Binary File", new List<string> { ".bin" });
                }
                path = (await picker.PickSaveFileAsync())?.Path;
            }
            catch (Exception ex)
            {
                await ShowProblemAsync(xamlRoot, "Could not open the save dialog", ErrorText.FormatError(ex));
                return;
            }

            if (string.IsNullOrWhiteSpace(path))
            {
                return;
            }
            var folder = Path.GetDirectoryName(path);
            var fileName = Path.GetFileName(path);
            if (string.IsNullOrWhiteSpace(folder) || string.IsNullOrWhiteSpace(fileName))
            {
                await ShowProblemAsync(
                    xamlRoot,
                    "Choose a place to save",
                    "Pick a folder and a file name, then try again.");
                return;
            }
            destination = folder!;
            // Keep the name the user chose; the service still adds a number if it is already there.
            var renamed = selectedNodes[0] with { Name = fileName! };
            plan = new[] { new FolderDownloadItem(renamed, Array.Empty<FolderDownloadItem>()) };
        }
        else
        {
            string? path;
            try
            {
                path = (await new FolderPicker(windowId).PickSingleFolderAsync())?.Path;
            }
            catch (Exception ex)
            {
                await ShowProblemAsync(xamlRoot, "Could not open the folder picker", ErrorText.FormatError(ex));
                return;
            }
            if (string.IsNullOrWhiteSpace(path))
            {
                return;
            }
            destination = path!;
        }

        var dialog = new DownloadDialog(vault, plan, destination) { XamlRoot = xamlRoot };
        await DialogForm.ShowAsync(dialog);
        if (dialog.SessionExpired)
        {
            sessionEnded();
        }
    }

    private DownloadDialog(
        DriveVaultService vault,
        IReadOnlyList<FolderDownloadItem> plan,
        string destination)
    {
        InitializeComponent();
        _vault = vault;
        _plan = plan;
        _destination = destination;
        _fileCount = FolderDownloadService.CountFiles(plan);
        _folderCount = FolderDownloadService.CountFolders(plan);
        FailureListView.ItemsSource = _failures;

        SummaryText.Text = _fileCount == 0
            ? $"There are no files inside. Saving {ItemCount(_folderCount, "empty folder", "empty folders")} to {destination}."
            : $"Saving {ItemCount(_fileCount, "file", "files")}" +
              (_folderCount > 0 ? $" and {ItemCount(_folderCount, "folder", "folders")}" : string.Empty) +
              $" to {destination}.";
        ProgressText.Text = _fileCount == 0 ? "No files to download." : $"0 of {_fileCount:N0} files";

        Closing += OnClosing;
        Closed += (_, _) => _cancellation.Dispose();
        _ = RunAsync();
    }

    private static DownloadNode ToNode(DriveItemViewModel item) =>
        new(item.NodeId, item.ParentId, item.Name, item.IsDir, item.SizeBytes);

    private async Task RunAsync()
    {
        var progress = new Progress<FolderDownloadProgress>(OnProgress);
        try
        {
            var result = await FolderDownloadService.DownloadAsync(
                _plan,
                _destination,
                (nodeId, path) => _vault.DownloadFileAsync(nodeId, path),
                progress,
                ErrorText.FormatError,
                DriveVaultService.IsUnauthorized,
                _cancellation.Token);
            _running = false;
            ShowResult(result);
        }
        catch (Exception ex)
        {
            _running = false;
            AppEventLog.LogActionErrorOrOffline(AppAction.Download, OfflineOperation.Transfer, ex);
            SessionExpired = DriveVaultService.IsUnauthorized(ex);
            Title = SessionExpired ? "Session ended" : "Could not download";
            CloseButtonText = "Close";
            IsPrimaryButtonEnabled = false;
            SummaryText.Text = SessionExpired
                ? "Your session ended before everything was saved. Sign in again to finish downloading. Files already saved stay on this PC."
                : ErrorText.FormatError(ex);
            ProgressBar.IsIndeterminate = false;
            ProgressText.Text = string.Empty;
            FailureHeaderText.Text = "What failed";
            EmptyStateText.Text = "The download could not be completed.";
            EmptyStateText.Visibility = Visibility.Visible;
            FailureListView.Visibility = Visibility.Collapsed;
        }
    }

    private void OnProgress(FolderDownloadProgress progress)
    {
        if (!_running)
        {
            return;
        }
        ProgressBar.IsIndeterminate = false;
        var fraction = progress.TotalBytes > 0
            ? (double)progress.CompletedBytes / progress.TotalBytes
            : progress.TotalFiles > 0
                ? (double)progress.CompletedFiles / progress.TotalFiles
                : 0;
        ProgressBar.Value = Math.Clamp(fraction * 100.0, 0, 100);

        if (progress.TotalFiles == 0)
        {
            ProgressText.Text = "No files to download.";
            return;
        }

        var line = $"{progress.CompletedFiles:N0} of {progress.TotalFiles:N0} files";
        if (progress.TotalBytes > 0)
        {
            line += $" · {PresentationFormat.FormatBytes(progress.CompletedBytes)} of {PresentationFormat.FormatBytes(progress.TotalBytes)}";
        }
        if (!string.IsNullOrEmpty(progress.CurrentPath))
        {
            line += Environment.NewLine + progress.CurrentPath;
        }
        ProgressText.Text = line;
    }

    private void ShowResult(FolderDownloadResult result)
    {
        var canceled = result.Cancelled || result.SessionExpired
            ? Math.Max(0, result.TotalFiles - result.FilesDownloaded - result.Failures.Count)
            : 0;
        AppEventLog.Current.LogDownloadsFinished(
            result.FilesDownloaded,
            result.Failures.Count,
            canceled,
            _elapsed.ElapsedMilliseconds);
        SessionExpired = result.SessionExpired;
        Title = result.SessionExpired ? "Session ended"
            : result.Cancelled ? "Download stopped"
            : result.Failures.Count > 0 ? "Download finished with problems"
            : "Download finished";
        CloseButtonText = "Close";
        IsPrimaryButtonEnabled = true;
        ProgressBar.IsIndeterminate = false;
        if (!result.Cancelled && !result.SessionExpired && result.TotalFiles > 0)
        {
            ProgressBar.Value = 100;
        }

        var failed = result.Failures.Count;
        SummaryText.Text = result.SessionExpired
            ? $"Your session ended before everything was saved. {result.FilesDownloaded} of {result.TotalFiles} files were saved before that. Sign in again to download the rest."
            : result.Cancelled
                ? $"Download stopped. {result.FilesDownloaded} of {result.TotalFiles} files were saved. Files already saved stay on this PC."
                : failed > 0
                    ? $"Saved {result.FilesDownloaded} of {result.TotalFiles} files. {ItemCount(failed, "item", "items")} could not be saved; see the list below."
                    : result.TotalFiles == 0
                        ? $"Saved {ItemCount(result.FoldersCreated, "empty folder", "empty folders")} to {_destination}."
                        : $"Saved {ItemCount(result.FilesDownloaded, "file", "files")}" +
                          (result.FoldersCreated > 0 ? $" and {ItemCount(result.FoldersCreated, "folder", "folders")}" : string.Empty) +
                          $" to {_destination}.";

        _failures.Clear();
        foreach (var failure in result.Failures)
        {
            _failures.Add(new DownloadFailureRow(failure.RelativePath, failure.Reason));
        }

        if (_failures.Count == 0)
        {
            FailureHeaderText.Text = "What failed";
            EmptyStateText.Text = result.Cancelled || result.SessionExpired
                ? "No items failed before it stopped."
                : result.TotalFiles == 0
                    ? "The empty folder was saved."
                    : "Everything was saved.";
            EmptyStateText.Visibility = Visibility.Visible;
            FailureListView.Visibility = Visibility.Collapsed;
        }
        else
        {
            FailureHeaderText.Text = $"What failed ({_failures.Count:N0})";
            EmptyStateText.Visibility = Visibility.Collapsed;
            FailureListView.Visibility = Visibility.Visible;
        }
    }

    private void OnClosing(ContentDialog sender, ContentDialogClosingEventArgs args)
    {
        if (!_running)
        {
            return;
        }
        args.Cancel = true;
        if (!_cancellation.IsCancellationRequested)
        {
            _cancellation.Cancel();
            ProgressText.Text = "Stopping after the current file...";
        }
    }

    private void OnOpenFolderClick(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        try
        {
            Process.Start(new ProcessStartInfo(_destination) { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            args.Cancel = true;
            StatusBar.Severity = InfoBarSeverity.Error;
            StatusBar.Title = "Could not open the folder";
            StatusBar.Message = ErrorText.FormatError(ex);
            StatusBar.IsOpen = true;
        }
    }

    private static string ItemCount(int count, string one, string many) =>
        count == 1 ? $"1 {one}" : $"{count:N0} {many}";

    private static async Task ShowProblemAsync(XamlRoot xamlRoot, string title, string message)
    {
        var dialog = new ContentDialog
        {
            Title = title,
            Content = new TextBlock { Text = message, TextWrapping = TextWrapping.Wrap },
            CloseButtonText = "Close",
            XamlRoot = xamlRoot,
        };
        await DialogForm.ShowAsync(dialog);
    }
}
