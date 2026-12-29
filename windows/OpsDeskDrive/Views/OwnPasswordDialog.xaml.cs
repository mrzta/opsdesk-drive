using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

/// <summary>The first sign-in to a new server, after the starting password that its setup showed.</summary>
public sealed partial class OwnPasswordDialog : ContentDialog
{
    public OwnPasswordDialog(string username)
    {
        InitializeComponent();
        UsernameText.Text = $"You sign in as {username}";
    }

    public string Password => NewPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(
            this,
            root,
            ProblemBar,
            BusyBar,
            () => DialogForm.CheckNewPassword(NewPasswordBox.Password, ConfirmPasswordBox.Password),
            submit);
}
