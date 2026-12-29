using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class AboutSection : UserControl
{
    public event EventHandler? CheckForUpdatesRequested;

    public AboutSection()
    {
        InitializeComponent();
    }

    public void SetVersion(string version)
    {
        VersionText.Text = $"OpsDesk Drive {version}";
    }

    public void HideUpdateButton() => UpdateButton.Visibility = Visibility.Collapsed;

    private void OnCheckForUpdatesClick(object sender, RoutedEventArgs e)
    {
        CheckForUpdatesRequested?.Invoke(this, EventArgs.Empty);
    }
}
