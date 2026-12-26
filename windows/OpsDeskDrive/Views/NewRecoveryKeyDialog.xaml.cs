using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class NewRecoveryKeyDialog : ContentDialog
{
    public NewRecoveryKeyDialog()
    {
        InitializeComponent();
    }

    public string CurrentPassword => CurrentPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(
            this, root, ProblemBar, BusyBar, () => CurrentPassword.Length == 0 ? "Enter your password." : null, submit);
}
