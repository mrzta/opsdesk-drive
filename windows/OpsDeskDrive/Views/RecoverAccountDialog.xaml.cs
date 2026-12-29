using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class RecoverAccountDialog : ContentDialog
{
    public RecoverAccountDialog(string email)
    {
        InitializeComponent();
        EmailBox.Text = email;
    }

    public string Email => EmailBox.Text.Trim();
    public string RecoveryKey => RecoveryKeyBox.Text.Trim();
    public string NewPassword => NewPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        !Email.Contains('@') ? "Enter your email."
        : RecoveryKey.Length == 0 ? "Enter your recovery key."
        : DialogForm.CheckNewPassword(NewPasswordBox.Password, ConfirmPasswordBox.Password);
}
