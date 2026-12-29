using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed partial class TwoStepSignInDialog : ContentDialog
{
    public TwoStepSignInDialog()
    {
        InitializeComponent();
    }

    public string Code => CodeBox.Text.Trim();

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        Code.Length == 0 ? "Enter an authenticator or backup code." : null;
}
