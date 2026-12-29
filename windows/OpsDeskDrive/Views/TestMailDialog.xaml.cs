using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

public sealed partial class TestMailDialog : ContentDialog
{
    public TestMailDialog() => InitializeComponent();

    public string Email => EmailBox.Text.Trim();

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(
            this, root, ProblemBar, BusyBar,
            () => Email.Contains('@') ? null : "Type an email address first.", submit);
}
