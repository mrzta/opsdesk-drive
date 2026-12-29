using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Views;

public sealed partial class MailSettingsDialog : ContentDialog
{
    private readonly bool _ready;

    internal MailSettingsDialog(MailSettings? current)
    {
        InitializeComponent();
        if (current is not null)
        {
            HostBox.Text = current.Host;
            SecurityBox.SelectedIndex = current.Security == "starttls" ? 1 : 0;
            PortBox.Text = current.Port.ToString();
            UsernameBox.Text = current.Username;
            SenderBox.Text = current.Sender;
            MailPasswordBox.PlaceholderText = current.HasPassword ? "Leave it empty to keep the current one" : string.Empty;
            SecondaryButtonText = "Turn off";
            SecondaryButtonClick += (_, _) => TurnedOff = true;
        }
        _ready = true;
    }

    public bool TurnedOff { get; private set; }

    public string? Password => MailPasswordBox.Password is { Length: > 0 } password ? password : null;

    internal MailSettings Settings => new(
        HostBox.Text.Trim(),
        ushort.TryParse(PortBox.Text.Trim(), out var port) ? port : (ushort)0,
        SecurityBox.SelectedIndex == 1 ? "starttls" : "tls",
        UsernameBox.Text.Trim(),
        SenderBox.Text.Trim(),
        false);

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(this, root, ProblemBar, BusyBar, Check, submit);

    private string? Check() =>
        HostBox.Text.Trim().Length == 0 ? "Type the name of the mail server first."
        : Settings.Port == 0 ? "The port is a number, usually 465 or 587."
        : !SenderBox.Text.Contains('@') ? "The sender needs an email address."
        : null;

    private void OnSecurityChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_ready && PortBox.Text.Trim() is "465" or "587" or "")
        {
            PortBox.Text = SecurityBox.SelectedIndex == 1 ? "587" : "465";
        }
    }
}
