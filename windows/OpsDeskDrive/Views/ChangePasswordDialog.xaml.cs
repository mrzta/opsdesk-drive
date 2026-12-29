using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class ChangePasswordDialog : ContentDialog
{
    public ChangePasswordDialog()
    {
        InitializeComponent();
    }

    /// <summary>The same questions, for when a device was lost and the drive gets new keys too.</summary>
    public static ChangePasswordDialog ForLostDevice()
    {
        var dialog = new ChangePasswordDialog
        {
            Title = "Lock out a lost device",
            PrimaryButtonText = "Lock it out",
        };
        dialog.ExplanationText.Text =
            "Every other device is signed out, and your drive gets new keys and a new password. The lost device can't " +
            "open anything you add from now on. Files that are already here keep their old keys until they change. " +
            "Your recovery key stops working, so you make a new one next. Links of file requests need to be shared again.";
        return dialog;
    }

    public string CurrentPassword => CurrentPasswordBox.Password;
    public string NewPassword => NewPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        CurrentPassword.Length == 0 ? "Enter your current password."
        : DialogForm.CheckNewPassword(NewPasswordBox.Password, ConfirmPasswordBox.Password);
}
