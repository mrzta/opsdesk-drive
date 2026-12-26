using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class RecoveryPasswordDialog : ContentDialog
{
    public RecoveryPasswordDialog()
    {
        InitializeComponent();
    }

    public string CurrentPassword => CurrentPasswordBox.Password ?? string.Empty;
}
