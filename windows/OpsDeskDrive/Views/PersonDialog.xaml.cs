using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>Who somebody is and how much they may store, for a new invitation or to change it.</summary>
public sealed partial class PersonDialog : ContentDialog
{
    internal PersonDialog(PersonSummary? person = null)
    {
        InitializeComponent();
        if (person is null)
        {
            return;
        }
        Title = "Change name or limit";
        PrimaryButtonText = "Save";
        IntroText.Visibility = Visibility.Collapsed;
        NameBox.Text = person.Name ?? string.Empty;
        EmailBox.Text = person.Email ?? string.Empty;
        LimitBox.Text = PeopleFormat.LimitInGigabytes(person.LimitBytes);
    }

    public string PersonName => NameBox.Text.Trim();

    public string? Email => EmailBox.Text.Trim() is { Length: > 0 } email ? email : null;

    public ulong? Limit => PeopleFormat.TryParseLimit(LimitBox.Text, out var limit) ? limit : null;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        PersonName.Length == 0 ? "Type a name first."
        : Email is { } email && !email.Contains('@') ? "This is not an email address."
        : !PeopleFormat.TryParseLimit(LimitBox.Text, out _) ? "Type the limit as a number, such as 50."
        : null;
}
