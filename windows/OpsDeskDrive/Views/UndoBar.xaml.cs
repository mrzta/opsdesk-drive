using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class UndoBar : UserControl
{
    private DispatcherTimer? _hideTimer;

    public event EventHandler? UndoRequested;

    public UndoBar()
    {
        InitializeComponent();
    }

    public void ShowMessage(string message)
    {
        MessageText.Text = message;
        _hideTimer ??= CreateHideTimer();
        _hideTimer.Stop();
        _hideTimer.Start();
        SetBusy(false);
        BarCard.Visibility = Visibility.Visible;
    }

    public void BeginUndo()
    {
        _hideTimer?.Stop();
        MessageText.Text = "Undoing...";
        SetBusy(true);
        BarCard.Visibility = Visibility.Visible;
    }

    public void FinishUndo()
    {
        _hideTimer?.Stop();
        SetBusy(false);
        BarCard.Visibility = Visibility.Collapsed;
    }

    public void HideBar()
    {
        _hideTimer?.Stop();
        SetBusy(false);
        BarCard.Visibility = Visibility.Collapsed;
    }

    private DispatcherTimer CreateHideTimer()
    {
        var timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(10) };
        timer.Tick += (_, _) => HideBar();
        return timer;
    }

    private void SetBusy(bool busy)
    {
        UndoButton.IsEnabled = !busy;
        UndoProgress.IsActive = busy;
        UndoProgress.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnUndoClick(object sender, RoutedEventArgs e) =>
        UndoRequested?.Invoke(this, EventArgs.Empty);
}
