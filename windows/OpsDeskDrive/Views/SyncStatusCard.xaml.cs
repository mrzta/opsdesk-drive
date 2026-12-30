using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>Shows how syncing is going, looked at every second while on screen and now and then otherwise.</summary>
public sealed partial class SyncStatusCard : UserControl
{
    private static readonly TimeSpan OnScreen = TimeSpan.FromSeconds(1);
    private static readonly TimeSpan OutOfSight = TimeSpan.FromSeconds(5);
    private readonly DispatcherTimer _timer = new();
    private IReadOnlyList<string> _activity = [];
    private bool _paused;
    private bool _pauseRequested;
    private bool _sending;
    private string? _error;

    /// <summary>The headline, for the line at the bottom of the menu.</summary>
    public event Action<string>? HeadlineChanged;

    /// <summary>Asks whether to go on with the older copy, and does.</summary>
    public Func<Task>? OlderCopyChosen { get; set; }

    public SyncStatusCard()
    {
        InitializeComponent();
        _timer.Tick += (_, _) => Refresh();
        Unloaded += (_, _) => _timer.Stop();
    }

    /// <summary>The line at the bottom of the menu needs it too, before the card was ever on screen.</summary>
    public void Watch(bool onScreen)
    {
        _timer.Interval = onScreen ? OnScreen : OutOfSight;
        Refresh();
        _timer.Start();
    }

    public void Stop() => _timer.Stop();

    /// <summary>For the pictures of the app.</summary>
    public void ShowSample()
    {
        Stop();
        HeadlineText.Text = "Up to date";
        DetailText.Visibility = Visibility.Collapsed;
        HeadlineChanged?.Invoke(HeadlineText.Text);
    }

    private void Refresh()
    {
        var running = SyncStatusService.IsRunning();
        var status = running ? SyncStatusService.Read() : null;
        // With no new reading, such as while the file is being replaced, keep what was known.
        if (status is not null || !running)
        {
            _paused = status?.State == "paused";
        }
        _pauseRequested &= running && !_paused;

        HeadlineText.Text = !running ? "Syncing is not running"
            : status is null ? "Checking"
            : status.State == "problem" ? "Sync problem"
            : status.State is "needs_attention" or "deleted_elsewhere" ? "Needs attention"
            : status.State == "older_copy" ? "The server went back in time"
            : status.State == "up_to_date" && status.FilesLeft > 0 ? "Waiting to upload"
            : status.Message;
        HeadlineChanged?.Invoke(HeadlineText.Text);

        var details = new List<string>();
        if (_error is not null)
        {
            details.Add(_error);
        }
        if (!running)
        {
            details.Add("It starts again when you next sign in to Windows.");
        }
        if (status?.State == "problem")
        {
            details.Add(status.Message);
        }
        if (status?.State == "needs_attention")
        {
            details.Add(status.Message);
            details.Add("Open the tray menu to choose Delete them everywhere or Put them back.");
        }
        if (status?.State == "deleted_elsewhere")
        {
            details.Add(status.Message);
            details.Add("Open the tray menu to keep them, which stores them again, or to remove them from this PC too.");
        }
        if (status?.State == "older_copy")
        {
            details.Add(
                "It is showing an older copy of your drive than this PC has seen, so newer files may be missing. " +
                "Nothing on this PC was changed. Go on only if the server was restored from a backup. What is newer " +
                "on this PC is then stored again.");
        }
        OlderCopyButton.Visibility = status?.State == "older_copy" ? Visibility.Visible : Visibility.Collapsed;
        if (status is { FilesLeft: > 0 })
        {
            details.Add(status.FilesLeft == 1 ? "1 file left" : $"{status.FilesLeft} files left");
        }
        if (status is { State: "paused", Waiting: true })
        {
            details.Add("It carries on by itself. You can change this under Speed and battery.");
        }
        if (_pauseRequested)
        {
            // The program finishes the step it is on first.
            details.Add("Will pause when the current sync finishes.");
        }
        DetailText.Text = string.Join(Environment.NewLine, details);
        DetailText.Visibility = details.Count > 0 ? Visibility.Visible : Visibility.Collapsed;

        PauseButton.Content = _paused ? "Resume" : "Pause";
        PauseButton.IsEnabled = running && !_sending && status?.Waiting != true;
        SyncNowButton.IsEnabled = running && !_paused && !_sending;

        IReadOnlyList<string> activity = !running ? [] : status?.Activity ?? _activity;
        if (!activity.SequenceEqual(_activity))
        {
            _activity = activity;
            ActivityList.ItemsSource = activity;
        }
        ActivityHeading.Visibility = _activity.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private async void OnSyncNowClick(object sender, RoutedEventArgs e)
    {
        await SendAsync("sync-now");
    }

    private async void OnOlderCopyClick(object sender, RoutedEventArgs e)
    {
        if (OlderCopyChosen is { } chosen)
        {
            await chosen();
            Refresh();
        }
    }

    private async void OnPauseClick(object sender, RoutedEventArgs e)
    {
        var pause = !_paused;
        _pauseRequested = pause;
        await SendAsync(pause ? "pause" : "resume");
    }

    private async Task SendAsync(string command)
    {
        _sending = true;
        _error = null;
        Refresh();
        try
        {
            await SyncStatusService.SendAsync(command);
        }
        catch (Exception ex)
        {
            AppEventLog.Current.LogActionFailed(AppAction.SyncCommand, ex);
            _pauseRequested = false;
            _error = ex is InvalidOperationException
                ? ErrorText.FormatError(ex)
                : "That did not work. Reinstall OpsDesk Drive if it keeps happening.";
        }
        finally
        {
            _sending = false;
            Refresh();
        }
    }
}
