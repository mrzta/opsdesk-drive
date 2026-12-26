using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class UpgradeVaultDialog : ContentDialog
{
    public UpgradeVaultDialog(string email)
    {
        InitializeComponent();
        EmailBox.Text = email;
    }

    public string ApiToken => ApiTokenBox.Text?.Trim() ?? string.Empty;
    public string VaultPassword => VaultPasswordBox.Password ?? string.Empty;
    public string Email => EmailBox.Text?.Trim() ?? string.Empty;
    public string NewPassword => NewPasswordBox.Password ?? string.Empty;
    public string ConfirmPassword => ConfirmPasswordBox.Password ?? string.Empty;
}
