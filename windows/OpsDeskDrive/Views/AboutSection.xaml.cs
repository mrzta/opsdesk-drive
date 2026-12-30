using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class AboutSection : UserControl
{
    public AboutSection()
    {
        InitializeComponent();
    }

    public void SetVersion(string version)
    {
        VersionText.Text = $"OpsDesk Drive {version}";
    }
}
