using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed partial class RemovePersonDialog : ContentDialog
{
    internal RemovePersonDialog(PersonSummary person)
    {
        InitializeComponent();
        var name = person.Name ?? "this person";
        Title = $"Remove {name}?";
        IntroText.Text = person.JoinedAt is null
            ? $"The invitation for {name} stops working."
            : $"{name} is signed out everywhere, and {PeopleFormat.Bytes(person.UsedBytes)} of their files are deleted from the server. " +
              "Folders that they share go too, for everybody in them. Nobody can bring them back.";
        SureBox.Visibility = person.JoinedAt is null ? Visibility.Collapsed : Visibility.Visible;
    }

    public string Password => CurrentPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(
            this,
            root,
            ProblemBar,
            BusyBar,
            () => Password.Length == 0 ? "Type your password first."
                : SureBox.Visibility == Visibility.Visible && SureBox.IsChecked != true ? "Tick the box to confirm."
                : null,
            submit);
}
