using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading.Tasks;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>Shows how syncing is going, refreshed every second while on screen.</summary>
public sealed partial class SyncStatusCard : UserControl
{
    private readonly DispatcherTimer _timer = new() { Interval = TimeSpan.FromSeconds(1) };
    private IReadOnlyList<string> _activity = [];
    private bool _paused;
    private bool _pauseRequested;
    private bool _sending;
    private string? _error;

    /// <summary>The headline, for the line at the bottom of the menu.</summary>
    public event Action<string>? HeadlineChanged;

    public SyncStatusCard()
    {
        InitializeComponent();
        _timer.Tick += (_, _) => Refresh();
        Loaded += (_, _) =>
        {
            Refresh();
            _timer.Start();
        };
        Unloaded += (_, _) => _timer.Stop();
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
            : status.State == "needs_attention" ? "Needs attention"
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
        if (status is { FilesLeft: > 0 })
        {
            details.Add(status.FilesLeft == 1 ? "1 file left" : $"{status.FilesLeft} files left");
        }
        if (_pauseRequested)
        {
            // The program finishes the step it is on first.
            details.Add("Will pause when the current sync finishes.");
        }
        DetailText.Text = string.Join(Environment.NewLine, details);
        DetailText.Visibility = details.Count > 0 ? Visibility.Visible : Visibility.Collapsed;

        PauseButton.Content = _paused ? "Resume" : "Pause";
        PauseButton.IsEnabled = running && !_sending;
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
