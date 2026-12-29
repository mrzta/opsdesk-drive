using Microsoft.UI.Xaml;
using OpsDeskDrive.Services;

namespace OpsDeskDrive;

public sealed partial class MainWindow
{
    private DispatcherTimer? _detailsRefreshTimer;

    private void InitDetailsPane()
    {
        DetailsPaneControl.Initialize(_vault, OnSessionEnded);
        DetailsPaneControl.CloseRequested += (_, _) => SetDetailsPaneOpen(false, save: true);
        FilesListView.SelectionChanged += (_, _) => QueueDetailsRefresh();
        _shown.CollectionChanged += (_, _) => QueueDetailsRefresh();
        SetDetailsPaneOpen(DetailsPanePreference.Load(), save: false);
    }

    private void OnDetailsToggleClick(object sender, RoutedEventArgs e) =>
        SetDetailsPaneOpen(DetailsPaneControl.Visibility != Visibility.Visible, save: true);

    private void SetDetailsPaneOpen(bool open, bool save)
    {
        DetailsPaneControl.Visibility = VisibleIf(open);
        if (save)
        {
            DetailsPanePreference.Save(open);
        }
        if (open)
        {
            DetailsPaneControl.ShowSelection(Selected, _all);
        }
    }

    private void QueueDetailsRefresh()
    {
        if (DetailsPaneControl.Visibility != Visibility.Visible)
        {
            return;
        }
        _detailsRefreshTimer ??= CreateDetailsRefreshTimer();
        _detailsRefreshTimer.Stop();
        _detailsRefreshTimer.Start();
    }

    private DispatcherTimer CreateDetailsRefreshTimer()
    {
        var timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(60) };
        timer.Tick += (_, _) =>
        {
            timer.Stop();
            RefreshDetailsNow();
        };
        return timer;
    }

    private void RefreshDetailsNow()
    {
        if (DetailsPaneControl.Visibility == Visibility.Visible)
        {
            DetailsPaneControl.ShowSelection(Selected, _all);
        }
    }
}
