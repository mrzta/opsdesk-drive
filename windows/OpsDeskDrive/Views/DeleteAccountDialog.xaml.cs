using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class DeleteAccountDialog : ContentDialog
{
    public DeleteAccountDialog(bool serverMakesBackups)
    {
        InitializeComponent();
        BackupsText.Visibility = serverMakesBackups ? Visibility.Visible : Visibility.Collapsed;
    }

    public string CurrentPassword => CurrentPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        CurrentPassword.Length == 0 ? "Enter your password."
        : SureBox.IsChecked != true ? "Tick the box to confirm that everything is deleted."
        : null;
}
