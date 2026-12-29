using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record BackupRowViewModel(
    string Path,
    string Name,
    bool On,
    string State,
    string Message,
    int Missing)
{
    public Visibility MessageVisibility => On ? Visibility.Visible : Visibility.Collapsed;

    public Visibility QuestionVisibility =>
        State == "question" ? Visibility.Visible : Visibility.Collapsed;
}

/// <summary>Chooses which folders of this PC are backed up. The background program does it.</summary>
public sealed partial class BackupPage : UserControl
{
    private static readonly TimeSpan AnswerTime = TimeSpan.FromSeconds(5);
    private readonly DispatcherTimer _timer = new() { Interval = TimeSpan.FromSeconds(1) };
    private readonly ObservableCollection<BackupRowViewModel> _rows = new();
    private Func<Task<string?>>? _pickFolder;
    /// <summary>How many requests the background program had dealt with when last read.</summary>
    private long _answered = -1;
    private bool _sending;

    public BackupPage()
    {
        InitializeComponent();
        FoldersListView.ItemsSource = _rows;
        _timer.Tick += (_, _) => Refresh();
    }

    public void Initialize(Func<Task<string?>> pickFolder)
    {
        _pickFolder = pickFolder;
    }

    /// <summary>Show how the backups are going for as long as the page is on screen.</summary>
    public void SetVisible(bool visible)
    {
        Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
        if (visible)
        {
            Refresh();
            _timer.Start();
        }
        else
        {
            _timer.Stop();
        }
    }

    private void Refresh()
    {
        var running = SyncStatusService.IsRunning();
        var status = running ? SyncStatusService.Read() : null;
        // With no new reading, such as while the file is being replaced, keep what was known.
        if (running && status is null && _rows.Count > 0)
        {
            return;
        }

        var backup = status?.Backup;
        var folders = backup?.Folders ?? [];
        AddFolderButton.IsEnabled = backup is not null && !_sending;
        EmptyText.Text = running
            ? "Connecting"
            : "Syncing is not running. It starts again when you next sign in to Windows.";
        EmptyText.Visibility = folders.Count > 0 ? Visibility.Collapsed : Visibility.Visible;

        var paused = status?.State == "paused";
        for (var i = 0; i < folders.Count; i++)
        {
            var folder = folders[i];
            var row = new BackupRowViewModel(
                folder.Path,
                folder.Name,
                folder.On,
                folder.State,
                paused && folder.State == "waiting" ? "Paused" : folder.Message,
                folder.Missing);
            // Only rows that changed, so that the others keep still.
            if (i == _rows.Count)
            {
                _rows.Add(row);
            }
            else if (_rows[i] != row)
            {
                _rows[i] = row;
            }
        }
        while (_rows.Count > folders.Count)
        {
            _rows.RemoveAt(_rows.Count - 1);
        }

        if (backup is not null && backup.Requests != _answered)
        {
            _answered = backup.Requests;
            ShowProblem(backup.Notice);
        }
    }

    private void ShowProblem(string? message)
    {
        PageStatus.Message = message ?? "";
        PageStatus.IsOpen = message is not null;
    }

    private async void OnAddFolderClick(object sender, RoutedEventArgs e)
    {
        if (_pickFolder is not null && await _pickFolder() is { } path)
        {
            await SendAsync("backup-on", path);
        }
    }

    private async void OnFolderToggled(object sender, RoutedEventArgs e)
    {
        // Also raised when a row is shown, before the switch and the row belong together again.
        await Task.Delay(50);
        if (sender is not ToggleSwitch { DataContext: BackupRowViewModel row } toggle ||
            toggle.IsOn == row.On)
        {
            return;
        }

        toggle.IsEnabled = false;
        await SendAsync(toggle.IsOn ? "backup-on" : "backup-off", row.Path);
        toggle.IsEnabled = true;
        // Back to how it was if the change was refused.
        if (toggle.DataContext is BackupRowViewModel now)
        {
            toggle.IsOn = now.On;
        }
    }

    private async void OnRemoveClick(object sender, RoutedEventArgs e)
    {
        if (sender is Button { DataContext: BackupRowViewModel row })
        {
            await SendAsync("backup-remove", row.Path, row.Missing.ToString());
        }
    }

    private async void OnKeepClick(object sender, RoutedEventArgs e)
    {
        if (sender is Button { DataContext: BackupRowViewModel row })
        {
            await SendAsync("backup-keep", row.Path);
        }
    }

    private async Task SendAsync(string command, params string[] arguments)
    {
        _sending = true;
        ShowProblem(null);
        var before = _answered;
        try
        {
            await SyncStatusService.SendAsync(command, arguments);
            for (var end = DateTime.UtcNow + AnswerTime; _answered == before && DateTime.UtcNow < end;)
            {
                await Task.Delay(100);
                Refresh();
            }
        }
        catch (Exception ex)
        {
            AppEventLog.Current.LogActionFailed(AppAction.BackupCommand, ex);
            ShowProblem(ex is InvalidOperationException
                ? ex.Message
                : "That did not work. Reinstall OpsDesk Drive if it keeps happening.");
        }
        finally
        {
            _sending = false;
            Refresh();
        }
    }
}
