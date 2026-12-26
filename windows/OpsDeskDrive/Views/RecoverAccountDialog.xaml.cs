using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class RecoverAccountDialog : ContentDialog
{
    public RecoverAccountDialog(string email)
    {
        InitializeComponent();
        EmailBox.Text = email;
    }

    public string Email => EmailBox.Text?.Trim() ?? string.Empty;
    public string RecoveryKey => RecoveryKeyBox.Text?.Trim() ?? string.Empty;
    public string NewPassword => NewPasswordBox.Password ?? string.Empty;
    public string ConfirmPassword => ConfirmPasswordBox.Password ?? string.Empty;
}
