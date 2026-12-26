using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class ChangePasswordDialog : ContentDialog
{
    public ChangePasswordDialog()
    {
        InitializeComponent();
    }

    public string CurrentPassword => CurrentPasswordBox.Password;
    public string NewPassword => NewPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        CurrentPassword.Length == 0 ? "Enter your current password."
        : DialogForm.CheckNewPassword(NewPasswordBox.Password, ConfirmPasswordBox.Password);
}
