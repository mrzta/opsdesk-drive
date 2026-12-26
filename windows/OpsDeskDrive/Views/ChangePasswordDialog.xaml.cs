using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class ChangePasswordDialog : ContentDialog
{
    public ChangePasswordDialog()
    {
        InitializeComponent();
    }

    public string CurrentPassword => CurrentPasswordBox.Password ?? string.Empty;
    public string NewPassword => NewPasswordBox.Password ?? string.Empty;
    public string ConfirmPassword => ConfirmPasswordBox.Password ?? string.Empty;
}
