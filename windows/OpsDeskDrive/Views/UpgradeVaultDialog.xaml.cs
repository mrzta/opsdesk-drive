using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class UpgradeVaultDialog : ContentDialog
{
    public UpgradeVaultDialog(string email)
    {
        InitializeComponent();
        EmailBox.Text = email;
    }

    public string ApiToken => ApiTokenBox.Password.Trim();
    public string VaultPassword => VaultPasswordBox.Password;
    public string Email => EmailBox.Text.Trim();
    public string NewPassword => NewPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        ApiToken.Length == 0 ? "Enter the API token of the server."
        : VaultPassword.Length == 0 ? "Enter the password of the older vault."
        : !Email.Contains('@') ? "Enter an email for the account."
        : DialogForm.CheckNewPassword(NewPasswordBox.Password, ConfirmPasswordBox.Password);
}
