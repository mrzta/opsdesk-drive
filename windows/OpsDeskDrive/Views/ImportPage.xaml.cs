using System.Collections.ObjectModel;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Windows.Storage.Pickers;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record OnlineOnlyRowViewModel(string RelativePath, string FormattedSize);

public sealed record ImportResultRowViewModel(
    string RelativePath,
    string FormattedSize,
    string Status,
    string Detail);

public sealed partial class ImportPage : UserControl
{
    private readonly ObservableCollection<OnlineOnlyRowViewModel> _onlineOnly = new();
    private readonly ObservableCollection<ImportResultRowViewModel> _results = new();
    private DriveVaultService? _vault;
    private WindowId _windowId;
    private ImportScanResult? _scan;
    private ImportPauseGate? _pauseGate;
    private CancellationTokenSource? _importCts;
    private Action? _sessionEnded;
    private bool _isScanning;
    private bool _isImporting;
    private bool _isPaused;

    public ImportPage()
    {
        InitializeComponent();
        OnlineOnlyListView.ItemsSource = _onlineOnly;
        ResultsListView.ItemsSource = _results;
        Unloaded += OnImportUnloaded;
    }

    public void Initialize(DriveVaultService vault, WindowId windowId, Action sessionEnded)
    {
        _vault = vault;
        _windowId = windowId;
        _sessionEnded = sessionEnded;
    }

    public void CancelImport()
    {
        _pauseGate?.Resume();
        _importCts?.Cancel();
    }

    public bool IsBusy => _isScanning || _isImporting;

    private async void OnChooseFolderClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || _isScanning || _isImporting)
        {
            return;
        }

        string? path;
        try
        {
            var picker = new FolderPicker(_windowId);
            path = (await picker.PickSingleFolderAsync())?.Path;
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Could not open the folder picker", ErrorText.FormatError(ex));
            return;
        }

        if (string.IsNullOrWhiteSpace(path))
        {
            return;
        }

        await ScanFolderAsync(path);
    }

    private async Task ScanFolderAsync(string path)
    {
        _isScanning = true;
        _scan = null;
        _onlineOnly.Clear();
        _results.Clear();
        ResultsEmptyText.Visibility = Visibility.Visible;
        OnlineOnlyPanel.Visibility = Visibility.Collapsed;
        FolderPathText.Text = path;
        SummaryText.Text = "Looking at this folder...";
        ProgressText.Text = string.Empty;
        ImportProgressBar.Visibility = Visibility.Collapsed;
        SetStatus(InfoBarSeverity.Informational, "Checking folder", "Counting files and how much space they use.");
        UpdateButtons();

        try
        {
            var scan = await Task.Run(() => ImportService.Scan(path));
            _scan = scan;
            PopulateSummary(scan);
            SetStatus(
                scan.UnreadableFolders.Count == 0 ? InfoBarSeverity.Success : InfoBarSeverity.Warning,
                "Folder ready",
                scan.UnreadableFolders.Count == 0
                    ? "Nothing has been copied yet."
                    : $"{scan.UnreadableFolders.Count} folder(s) could not be read and were left out.");
        }
        catch (Exception ex)
        {
            FolderPathText.Text = path;
            SummaryText.Text = "This folder could not be read.";
            SetStatus(InfoBarSeverity.Error, "Could not check the folder", ErrorText.FormatError(ex));
        }
        finally
        {
            _isScanning = false;
            UpdateButtons();
        }
    }

    private void PopulateSummary(ImportScanResult scan)
    {
        FolderPathText.Text = scan.RootPath;
        if (scan.Files.Count == 0)
        {
            SummaryText.Text = "No files were found in this folder.";
        }
        else
        {
            var summary = $"{scan.Files.Count:N0} file(s), {PresentationFormat.FormatBytes(scan.TotalBytes)}";
            if (scan.OnlineOnlyFiles.Count > 0)
            {
                summary += $" · {scan.OnlineOnlyFiles.Count:N0} online-only ({PresentationFormat.FormatBytes(scan.OnlineOnlyBytes)})";
            }
            SummaryText.Text = summary;
        }

        _onlineOnly.Clear();
        foreach (var file in scan.OnlineOnlyFiles)
        {
            _onlineOnly.Add(new OnlineOnlyRowViewModel(
                file.RelativePath,
                PresentationFormat.FormatBytes(file.SizeBytes)));
        }
        OnlineOnlyHeaderText.Text =
            $"{scan.OnlineOnlyFiles.Count:N0} online-only file(s), {PresentationFormat.FormatBytes(scan.OnlineOnlyBytes)}";
        OnlineOnlyPanel.Visibility = scan.OnlineOnlyFiles.Count > 0
            ? Visibility.Visible
            : Visibility.Collapsed;
    }

    private async void OnStartImportClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || _scan is null || _isScanning || _isImporting || _scan.Files.Count == 0)
        {
            return;
        }
        if (!_vault.IsConnected)
        {
            SetStatus(InfoBarSeverity.Warning, "Not signed in", "Sign in before importing files.");
            UpdateButtons();
            return;
        }

        if (_scan.OnlineOnlyFiles.Count > 0)
        {
            var confirm = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = "Download online-only files?",
                Content = $"{_scan.OnlineOnlyFiles.Count:N0} file(s) ({PresentationFormat.FormatBytes(_scan.OnlineOnlyBytes)}) are only in the cloud and must be downloaded to this PC first. The originals are not changed. Continue?",
                PrimaryButtonText = "Download and import",
                CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Close,
            };
            if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
            {
                return;
            }
        }

        _results.Clear();
        ResultsEmptyText.Visibility = Visibility.Collapsed;
        _isImporting = true;
        _isPaused = false;
        _pauseGate = new ImportPauseGate();
        _importCts = new CancellationTokenSource();
        PauseButton.Content = "Pause";
        PauseButton.IsEnabled = true;
        StopButton.IsEnabled = true;
        ImportProgressBar.Value = 0;
        ImportProgressBar.Visibility = Visibility.Visible;
        ProgressText.Text = $"0 of {_scan.Files.Count:N0} files";
        UpdateButtons();
        SetStatus(
            InfoBarSeverity.Informational,
            "Importing",
            "Folders and files are being recreated in your drive. Originals are not changed.");

        var progress = new Progress<ImportProgress>(UpdateProgress);
        var itemResults = new Progress<ImportItemResult>(AddResult);
        var started = System.Diagnostics.Stopwatch.StartNew();
        try
        {
            var summary = await ImportService.RunAsync(
                _vault,
                _scan,
                _pauseGate,
                progress,
                itemResults,
                _importCts.Token);

            AppEventLog.Current.LogUploadsFinished(
                summary.Imported,
                summary.Failed,
                0,
                started.ElapsedMilliseconds);
            if (summary.Skipped > 0)
            {
                AppEventLog.Current.LogFileSkipped(FileSkipReason.Other, summary.Skipped);
            }

            var message =
                $"{summary.Imported:N0} copied, {summary.Skipped:N0} skipped, {summary.Failed:N0} failed. The list below says why files were skipped, so check it before you remove the originals.";
            SetStatus(
                summary.Failed == 0 ? InfoBarSeverity.Success : InfoBarSeverity.Warning,
                summary.Failed == 0 ? "Import finished" : "Import finished with problems",
                message);
        }
        catch (OperationCanceledException)
        {
            SetStatus(
                InfoBarSeverity.Warning,
                "Import stopped",
                "Files already copied stay in your drive. The remaining files were not started.");
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
            SetStatus(
                InfoBarSeverity.Error,
                "Session expired",
                "Sign in again to finish importing. Files already copied stay in your drive.");
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.Import, OfflineOperation.Transfer, ex);
            SetStatus(InfoBarSeverity.Error, "Import failed", ImportService.FormatError(ex));
        }
        finally
        {
            _isImporting = false;
            _isPaused = false;
            _importCts?.Dispose();
            _importCts = null;
            _pauseGate = null;
            PauseButton.Content = "Pause";
            PauseButton.IsEnabled = false;
            StopButton.IsEnabled = false;
            UpdateButtons();
        }
    }

    private void OnPauseClick(object sender, RoutedEventArgs e)
    {
        if (!_isImporting || _pauseGate is null)
        {
            return;
        }

        if (!_isPaused)
        {
            _pauseGate.Pause();
            _isPaused = true;
            PauseButton.Content = "Resume";
            SetStatus(
                InfoBarSeverity.Informational,
                "Pausing",
                "The import pauses after the current file finishes. Click Resume to continue.");
        }
        else
        {
            _pauseGate.Resume();
            _isPaused = false;
            PauseButton.Content = "Pause";
            SetStatus(InfoBarSeverity.Informational, "Importing", "Continuing the import.");
        }
        UpdateButtons();
    }

    private void OnStopClick(object sender, RoutedEventArgs e)
    {
        if (!_isImporting)
        {
            return;
        }

        CancelImport();
        PauseButton.IsEnabled = false;
        StopButton.IsEnabled = false;
        SetStatus(
            InfoBarSeverity.Informational,
            "Stopping",
            "The import stops after the current file finishes.");
    }

    private void UpdateProgress(ImportProgress progress)
    {
        var fraction = progress.TotalBytes > 0
            ? (double)progress.CompletedBytes / progress.TotalBytes
            : progress.TotalFiles > 0
                ? (double)progress.CompletedFiles / progress.TotalFiles
                : 0;
        ImportProgressBar.Value = Math.Clamp(fraction * 100.0, 0, 100);

        var line =
            $"{progress.CompletedFiles:N0} of {progress.TotalFiles:N0} files · {PresentationFormat.FormatBytes(progress.CompletedBytes)} of {PresentationFormat.FormatBytes(progress.TotalBytes)}";
        if (!string.IsNullOrEmpty(progress.CurrentPath))
        {
            line += $"{Environment.NewLine}{progress.CurrentPath}";
        }
        ProgressText.Text = line;
    }

    private void AddResult(ImportItemResult result)
    {
        var status = result.Outcome switch
        {
            ImportItemOutcome.Imported => "Copied",
            ImportItemOutcome.Skipped => "Skipped",
            _ => "Failed",
        };
        _results.Add(new ImportResultRowViewModel(
            result.RelativePath,
            PresentationFormat.FormatBytes(result.SizeBytes),
            status,
            result.Message));
    }

    private void UpdateButtons()
    {
        var ready = _vault is { IsConnected: true };
        ChooseFolderButton.IsEnabled = !_isScanning && !_isImporting;
        StartImportButton.IsEnabled =
            !_isScanning && !_isImporting && ready && _scan is { Files.Count: > 0 };
        PauseButton.IsEnabled = _isImporting;
        StopButton.IsEnabled = _isImporting;
    }

    private void OnImportUnloaded(object sender, RoutedEventArgs e)
    {
        CancelImport();
    }

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Title = title;
        StatusBar.Message = message;
        StatusBar.IsOpen = true;
    }
}
