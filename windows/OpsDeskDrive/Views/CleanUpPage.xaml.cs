using System.Collections.ObjectModel;
using System.ComponentModel;
using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed class CleanUpFileViewModel : INotifyPropertyChanged
{
    private bool _isChosen;
    private string _compareStatus = string.Empty;

    public CleanUpFileViewModel(CleanUpFile file)
    {
        NodeId = file.NodeId;
        Name = file.Name;
        Folder = file.Folder;
        SizeBytes = file.SizeBytes;
    }

    public event PropertyChangedEventHandler? PropertyChanged;

    public string NodeId { get; }

    public string Name { get; }

    public string Folder { get; }

    public ulong SizeBytes { get; }

    public string FormattedSize => PresentationFormat.FormatBytes(SizeBytes);

    public string SelectionName => $"Choose {Name} in {Folder}";

    public bool IsChosen
    {
        get => _isChosen;
        set
        {
            if (_isChosen == value)
            {
                return;
            }
            _isChosen = value;
            OnPropertyChanged();
        }
    }

    public string CompareStatus
    {
        get => _compareStatus;
        set
        {
            if (_compareStatus == value)
            {
                return;
            }
            _compareStatus = value;
            OnPropertyChanged();
        }
    }

    private void OnPropertyChanged([CallerMemberName] string? propertyName = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));
}

public sealed class DuplicateGroupViewModel : INotifyPropertyChanged
{
    private bool _canCompare = true;
    private string _compareStatus = "Contents have not been checked.";

    public DuplicateGroupViewModel(
        string name,
        ulong sizeBytes,
        List<CleanUpFileViewModel> files)
    {
        Name = name;
        SizeBytes = sizeBytes;
        Files = files;
    }

    public event PropertyChangedEventHandler? PropertyChanged;

    public string Name { get; }

    public ulong SizeBytes { get; }

    public List<CleanUpFileViewModel> Files { get; }

    public string Details => $"{Files.Count} files, {PresentationFormat.FormatBytes(SizeBytes)} each";

    public bool CanCompare
    {
        get => _canCompare;
        set
        {
            if (_canCompare == value)
            {
                return;
            }
            _canCompare = value;
            OnPropertyChanged();
        }
    }

    public string CompareStatus
    {
        get => _compareStatus;
        set
        {
            if (_compareStatus == value)
            {
                return;
            }
            _compareStatus = value;
            OnPropertyChanged();
        }
    }

    private void OnPropertyChanged([CallerMemberName] string? propertyName = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));
}

public sealed partial class CleanUpPage : UserControl
{
    private readonly ObservableCollection<CleanUpFileViewModel> _largest = new();
    private readonly ObservableCollection<DuplicateGroupViewModel> _duplicates = new();
    private readonly Dictionary<string, CleanUpFileViewModel> _chosen = new(StringComparer.Ordinal);
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _busy;

    public CleanUpPage()
    {
        InitializeComponent();
        LargestList.ItemsSource = _largest;
        DuplicatesList.ItemsSource = _duplicates;
        UpdateSelectionControls();
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public async Task LoadAsync()
    {
        if (_vault is null || !_vault.IsConnected || _busy)
        {
            return;
        }

        _busy = true;
        StatusBar.IsOpen = false;
        SetBusyUi(true);
        ShowProgress("Looking through your files...");
        try
        {
            await LoadContentAsync();
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
        }
        catch (Exception ex)
        {
            ShowLoadFailure(ex);
        }
        finally
        {
            _busy = false;
            SetBusyUi(false);
            HideProgress();
        }
    }

    private async Task LoadContentAsync()
    {
        var vault = _vault ?? throw new InvalidOperationException("Not signed in.");
        _chosen.Clear();
        _largest.Clear();
        _duplicates.Clear();
        UpdateSelectionControls();

        LargestSummaryText.Text = string.Empty;
        DuplicatesSummaryText.Text = string.Empty;
        TrashTotalText.Text = "Checking...";
        TrashDetailText.Text = string.Empty;
        VersionsTotalText.Text = "Checking...";
        VersionsDetailText.Text = string.Empty;
        LargestEmptyText.Text = "No files in your drive yet.";
        LargestEmptyText.Visibility = Visibility.Collapsed;
        DuplicatesEmptyText.Text = "No files share a name and size.";
        DuplicatesEmptyText.Visibility = Visibility.Collapsed;

        ShowProgress("Looking through your files...");
        var nodes = await vault.ListNodesAsync();
        var files = nodes
            .Where(node => !node.IsDir)
            .Select(node => new CleanUpFile(
                node.NodeId,
                node.Name,
                FolderFor(node),
                node.SizeBytes,
                node.Version))
            .ToList();

        var byId = files.ToDictionary(file => file.NodeId, file => new CleanUpFileViewModel(file));
        foreach (var file in CleanUpPlanner.LargestFiles(files))
        {
            _largest.Add(byId[file.NodeId]);
        }
        foreach (var group in CleanUpPlanner.FindDuplicates(files))
        {
            _duplicates.Add(new DuplicateGroupViewModel(
                group.Name,
                group.SizeBytes,
                group.Files.Select(file => byId[file.NodeId]).ToList())
            {
                CanCompare = !_busy,
            });
        }
        ShowLists(files.Count);

        var totalSteps = files.Count + 2;
        SetProgress(1, totalSteps, "Checking the trash...");
        var trash = await vault.ListTrashAsync();
        var trashBytes = 0UL;
        foreach (var item in trash)
        {
            if (!item.IsDir)
            {
                trashBytes = SaturatingAdd(trashBytes, item.SizeBytes);
            }
        }
        if (trash.Count == 0)
        {
            TrashTotalText.Text = "Empty";
            TrashDetailText.Text = "Nothing is in the trash.";
        }
        else
        {
            TrashTotalText.Text = PresentationFormat.FormatBytes(trashBytes);
            TrashDetailText.Text = $"{Count(trash.Count, "item")} in the trash, kept for 30 days.";
        }

        var versionBytes = 0UL;
        var versionCount = 0;
        var versionChecks = 0;
        var versionProblems = 0;
        for (var i = 0; i < files.Count; i++)
        {
            var file = files[i];
            SetProgress(2 + i, totalSteps, $"Checking older versions ({i + 1} of {files.Count} files)...");
            if (file.Version <= 1)
            {
                continue;
            }
            versionChecks++;
            try
            {
                var versions = await vault.ListVersionsAsync(file.NodeId);
                foreach (var version in versions)
                {
                    versionBytes = SaturatingAdd(versionBytes, version.SizeBytes);
                    versionCount++;
                }
            }
            catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
            {
                throw;
            }
            catch
            {
                versionProblems++;
            }
        }
        SetProgress(totalSteps, totalSteps, "Finished.");

        if (versionChecks > 0 && versionProblems == versionChecks)
        {
            VersionsTotalText.Text = "Unavailable";
            VersionsDetailText.Text = "Older versions could not be checked right now.";
        }
        else if (versionCount == 0)
        {
            VersionsTotalText.Text = "None";
            VersionsDetailText.Text = versionProblems == 0
                ? "No older versions are kept."
                : "No older versions were found; some files could not be checked.";
        }
        else
        {
            VersionsTotalText.Text = PresentationFormat.FormatBytes(versionBytes);
            VersionsDetailText.Text = versionProblems == 0
                ? $"{Count(versionCount, "older version")} kept."
                : $"{Count(versionCount, "older version")} found; {Count(versionProblems, "file")} could not be checked.";
        }
        if (versionProblems > 0)
        {
            SetStatus(
                InfoBarSeverity.Warning,
                "Some older versions could not be checked",
                "Refresh to try again.");
        }
    }

    private void ShowLists(int fileCount)
    {
        LargestList.Visibility = VisibleIf(_largest.Count > 0);
        LargestEmptyText.Visibility = VisibleIf(_largest.Count == 0);
        LargestSummaryText.Text = _largest.Count == 0
            ? "No files"
            : fileCount > _largest.Count
                ? $"The {_largest.Count} largest of {fileCount} files"
                : Count(fileCount, "file");

        DuplicatesList.Visibility = VisibleIf(_duplicates.Count > 0);
        DuplicatesEmptyText.Visibility = VisibleIf(_duplicates.Count == 0);
        if (_duplicates.Count == 0)
        {
            DuplicatesSummaryText.Text = "None found";
        }
        else
        {
            var duplicateFiles = _duplicates.Sum(group => group.Files.Count);
            DuplicatesSummaryText.Text = $"{Count(_duplicates.Count, "group")}, {Count(duplicateFiles, "file")}";
        }
    }

    private void ShowLoadFailure(Exception ex)
    {
        _chosen.Clear();
        _largest.Clear();
        _duplicates.Clear();
        TrashTotalText.Text = "Unavailable";
        TrashDetailText.Text = string.Empty;
        VersionsTotalText.Text = "Unavailable";
        VersionsDetailText.Text = string.Empty;
        LargestSummaryText.Text = string.Empty;
        DuplicatesSummaryText.Text = string.Empty;
        LargestList.Visibility = Visibility.Collapsed;
        DuplicatesList.Visibility = Visibility.Collapsed;
        LargestEmptyText.Text = "Could not load your files.";
        LargestEmptyText.Visibility = Visibility.Visible;
        DuplicatesEmptyText.Text = "Could not load possible duplicates.";
        DuplicatesEmptyText.Visibility = Visibility.Visible;
        UpdateSelectionControls();
        SetStatus(InfoBarSeverity.Error, "Could not load clean up", ErrorText.FormatError(ex));
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await LoadAsync();

    private void OnFileCheckChanged(object sender, RoutedEventArgs e)
    {
        if (sender is not CheckBox box || box.DataContext is not CleanUpFileViewModel file)
        {
            return;
        }

        var chosen = box.IsChecked == true;
        if (file.IsChosen != chosen)
        {
            file.IsChosen = chosen;
        }
        if (chosen)
        {
            _chosen[file.NodeId] = file;
        }
        else
        {
            _chosen.Remove(file.NodeId);
        }
        UpdateSelectionControls();
    }

    private async void OnCompareContentsClick(object sender, RoutedEventArgs e)
    {
        if (_busy)
        {
            return;
        }
        var vault = _vault;
        if (vault is null)
        {
            return;
        }
        if (sender is not Button { DataContext: DuplicateGroupViewModel group } || group.Files.Count < 2)
        {
            return;
        }

        _busy = true;
        SetBusyUi(true);
        var checks = group.Files.Count - 1;
        var tempDir = Path.Combine(Path.GetTempPath(), "OpsDeskDrive", "compare-" + Guid.NewGuid().ToString("N"));
        try
        {
            foreach (var file in group.Files)
            {
                file.CompareStatus = string.Empty;
            }
            group.Files[0].CompareStatus = "First file";
            group.CompareStatus = "Checking contents...";
            ShowProgress("Checking contents...", 0, checks);
            Directory.CreateDirectory(tempDir);

            var basePath = Path.Combine(tempDir, "first");
            await vault.DownloadFileAsync(group.Files[0].NodeId, basePath);

            var same = 0;
            var different = 0;
            var failed = 0;
            for (var i = 1; i < group.Files.Count; i++)
            {
                var file = group.Files[i];
                SetProgress(i - 1, checks, $"Checking contents of {file.Name} in {file.Folder}...");
                try
                {
                    var candidatePath = Path.Combine(tempDir, $"copy-{i}");
                    await vault.DownloadFileAsync(file.NodeId, candidatePath);
                    var equal = await Task.Run(() => FilesAreEqual(basePath, candidatePath));
                    file.CompareStatus = equal ? "Same contents" : "Different contents";
                    if (equal)
                    {
                        same++;
                    }
                    else
                    {
                        different++;
                    }
                    try
                    {
                        File.Delete(candidatePath);
                    }
                    catch
                    {
                        // The temporary folder is cleaned up afterwards anyway.
                    }
                }
                catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
                {
                    throw;
                }
                catch (Exception ex)
                {
                    failed++;
                    file.CompareStatus = "Could not check: " + ErrorText.FormatError(ex);
                }
                SetProgress(i, checks, $"Checked {file.Name} in {file.Folder}.");
            }

            group.CompareStatus = failed > 0
                ? different > 0
                    ? "Some files differ, and some could not be checked."
                    : "Some files could not be checked."
                : different == 0
                    ? $"All {group.Files.Count} files have the same contents."
                    : same == 0
                        ? "The files have different contents."
                        : $"{same} of {checks} checked files match the first one; {different} differ.";
            SetStatus(
                failed == 0 && different == 0
                    ? InfoBarSeverity.Success
                    : failed > 0
                        ? InfoBarSeverity.Warning
                        : InfoBarSeverity.Informational,
                failed == 0 && different == 0
                    ? "Same contents"
                    : failed > 0
                        ? "Could not check every file"
                        : "Contents differ",
                group.CompareStatus);
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
        }
        catch (Exception ex)
        {
            group.CompareStatus = "Could not check contents: " + ErrorText.FormatError(ex);
            SetStatus(InfoBarSeverity.Error, "Could not compare contents", ErrorText.FormatError(ex));
        }
        finally
        {
            try
            {
                if (Directory.Exists(tempDir))
                {
                    Directory.Delete(tempDir, recursive: true);
                }
            }
            catch
            {
                // Best effort; the files are only temporary comparisons.
            }
            _busy = false;
            SetBusyUi(false);
            HideProgress();
        }
    }

    private async void OnMoveToTrashClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || _busy)
        {
            return;
        }
        var chosen = _chosen.Values.ToList();
        if (chosen.Count == 0)
        {
            return;
        }

        var count = chosen.Count;
        var confirm = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = "Move to trash?",
            Content = new TextBlock
            {
                Text = $"Move {Count(count, "file")} to the trash? You can restore {(count == 1 ? "it" : "them")} from the trash for 30 days. Nothing is deleted for good.",
                TextWrapping = TextWrapping.Wrap,
            },
            PrimaryButtonText = count == 1 ? "Move to trash" : $"Move {count} files to trash",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
        };
        if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary || _busy)
        {
            return;
        }
        await MoveToTrashAsync(chosen);
    }

    private async Task MoveToTrashAsync(IReadOnlyList<CleanUpFileViewModel> files)
    {
        var vault = _vault;
        if (vault is null)
        {
            return;
        }

        _busy = true;
        StatusBar.IsOpen = false;
        SetBusyUi(true);
        try
        {
            var moved = 0;
            var failures = new List<string>();
            for (var i = 0; i < files.Count; i++)
            {
                var file = files[i];
                ShowProgress($"Moving {file.Name} to the trash...", i, files.Count);
                try
                {
                    await vault.DeleteNodeAsync(file.NodeId);
                    moved++;
                }
                catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
                {
                    throw;
                }
                catch (Exception ex)
                {
                    failures.Add($"{file.Name}: {ErrorText.FormatError(ex)}");
                }
                SetProgress(i + 1, files.Count, $"Moved {i + 1} of {files.Count}.");
            }

            try
            {
                await LoadContentAsync();
            }
            catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
            {
                throw;
            }
            catch (Exception ex)
            {
                if (moved > 0)
                {
                    SetStatus(
                        InfoBarSeverity.Warning,
                        "Files moved, but the list could not be refreshed",
                        ErrorText.FormatError(ex));
                }
                else
                {
                    SetStatus(
                        InfoBarSeverity.Error,
                        "Could not move files to the trash",
                        failures.Count > 0 ? failures[0] : ErrorText.FormatError(ex));
                }
                return;
            }

            if (failures.Count == 0)
            {
                SetStatus(
                    InfoBarSeverity.Success,
                    "Moved to trash",
                    $"{Count(moved, "file")} moved to the trash. You can restore {(moved == 1 ? "it" : "them")} for 30 days.");
            }
            else if (moved > 0)
            {
                SetStatus(
                    InfoBarSeverity.Warning,
                    "Some files were not moved",
                    $"{Count(moved, "file")} moved to the trash. {Count(failures.Count, "file")} could not be moved: {string.Join("; ", failures.Take(2))}");
            }
            else
            {
                SetStatus(InfoBarSeverity.Error, "Could not move files to the trash", failures[0]);
            }
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Could not move files to the trash", ErrorText.FormatError(ex));
        }
        finally
        {
            _busy = false;
            SetBusyUi(false);
            HideProgress();
        }
    }

    private void SetBusyUi(bool busy)
    {
        BusyRing.IsActive = busy;
        BusyRing.Visibility = VisibleIf(busy);
        RefreshButton.IsEnabled = !busy;
        foreach (var group in _duplicates)
        {
            group.CanCompare = !busy;
        }
        UpdateSelectionControls();
    }

    private void UpdateSelectionControls()
    {
        var count = _chosen.Count;
        MoveToTrashButton.IsEnabled = !_busy && count > 0;
        MoveToTrashButton.Content = count > 0 ? $"Move {Count(count, "file")} to trash" : "Move to trash";
        SelectionText.Text = count == 0
            ? "Choose files above to move them to the trash."
            : $"{Count(count, "file")} chosen. You can restore them from the Trash page for 30 days.";
    }

    private void ShowProgress(string message, int value = 0, int maximum = 0)
    {
        ProgressPanel.Visibility = Visibility.Visible;
        ProgressText.Text = message;
        LoadProgressBar.IsIndeterminate = maximum <= 0;
        if (maximum > 0)
        {
            LoadProgressBar.Maximum = maximum;
            LoadProgressBar.Value = Math.Clamp(value, 0, maximum);
        }
        else
        {
            LoadProgressBar.Value = 0;
        }
    }

    private void SetProgress(int value, int maximum, string message) =>
        ShowProgress(message, value, maximum);

    private void HideProgress() => ProgressPanel.Visibility = Visibility.Collapsed;

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Title = title;
        StatusBar.Message = message;
        StatusBar.IsOpen = true;
    }

    private static string FolderFor(DriveItemViewModel node)
    {
        var path = node.Path ?? string.Empty;
        var suffix = "/" + node.Name;
        if (path.EndsWith(suffix, StringComparison.Ordinal))
        {
            path = path[..^suffix.Length];
        }
        path = path.Trim('/');
        return path.Length == 0 ? "My Drive" : "My Drive / " + path.Replace("/", " / ");
    }

    private static bool FilesAreEqual(string leftPath, string rightPath)
    {
        const int blockSize = 1024 * 1024;
        using var left = new FileStream(
            leftPath,
            FileMode.Open,
            FileAccess.Read,
            FileShare.Read,
            blockSize,
            FileOptions.SequentialScan);
        using var right = new FileStream(
            rightPath,
            FileMode.Open,
            FileAccess.Read,
            FileShare.Read,
            blockSize,
            FileOptions.SequentialScan);
        if (left.Length != right.Length)
        {
            return false;
        }

        var leftBuffer = new byte[blockSize];
        var rightBuffer = new byte[blockSize];
        while (true)
        {
            var leftRead = ReadBlock(left, leftBuffer);
            var rightRead = ReadBlock(right, rightBuffer);
            if (leftRead != rightRead)
            {
                return false;
            }
            if (leftRead == 0)
            {
                return true;
            }
            if (!leftBuffer.AsSpan(0, leftRead).SequenceEqual(rightBuffer.AsSpan(0, rightRead)))
            {
                return false;
            }
        }
    }

    private static int ReadBlock(Stream stream, byte[] buffer)
    {
        var read = 0;
        while (read < buffer.Length)
        {
            var next = stream.Read(buffer, read, buffer.Length - read);
            if (next == 0)
            {
                break;
            }
            read += next;
        }
        return read;
    }

    private static string Count(int number, string what) =>
        number == 1 ? $"1 {what}" : $"{number} {what}s";

    private static ulong SaturatingAdd(ulong left, ulong right) =>
        left > ulong.MaxValue - right ? ulong.MaxValue : left + right;

    private static Visibility VisibleIf(bool visible) =>
        visible ? Visibility.Visible : Visibility.Collapsed;
}
