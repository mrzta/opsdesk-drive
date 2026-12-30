using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

/// <summary>An invitation to pass on. It is only shown here: the server keeps nothing it could be made from.</summary>
public sealed partial class InvitationDialog : ContentDialog
{
    private readonly Invitation _invitation;
    private readonly DateTimeOffset _expires;
    private readonly Func<string, Task> _send;

    internal InvitationDialog(Invitation invitation, string name, string? email, bool mailReady, Func<string, Task> send)
    {
        InitializeComponent();
        _invitation = invitation;
        _expires = DateTimeOffset.FromUnixTimeMilliseconds(invitation.ExpiresAt);
        _send = send;
        Title = $"The invitation for {name}";
        IntroText.Text = $"Send this link to {name}. It opens the app, or shows where to get it. It works once, until {_expires.ToLocalTime():d MMMM}, and only for whoever opens it first, so send it privately.";
        LinkBox.Text = invitation.Link;
        if (QrCodeView.For(invitation.Link, 160, "QR code of the invitation link") is { } qr)
        {
            QrHolder.Content = qr;
            QrRow.Visibility = Visibility.Visible;
        }
        CodeText.Text = $"Starting password, if they type it themselves: {invitation.StartingPassword}";
        EmailBox.Text = email ?? string.Empty;
        MailCard.Visibility = mailReady ? Visibility.Visible : Visibility.Collapsed;
        AccessibilityService.Configure(this);
    }

    private void OnCopyLinkClick(object sender, RoutedEventArgs e) => Copy(_invitation.Link);

    private void OnCopyMessageClick(object sender, RoutedEventArgs e) =>
        Copy(PeopleFormat.Message(_invitation, _expires));

    private void Copy(string text)
    {
        var package = new DataPackage();
        package.SetText(text);
        // Not into the clipboard history or to other PCs: whoever has it can join.
        Clipboard.SetContentWithOptions(
            package, new ClipboardContentOptions { IsAllowedInHistory = false, IsRoamable = false });
        Tell(InfoBarSeverity.Success, "Copied.");
    }

    private async void OnSendClick(object sender, RoutedEventArgs e)
    {
        var email = EmailBox.Text.Trim();
        if (!email.Contains('@'))
        {
            Tell(InfoBarSeverity.Warning, "Type an email address first.");
            return;
        }
        SendButton.IsEnabled = false;
        Tell(InfoBarSeverity.Informational, "Sending...");
        try
        {
            await _send(email);
            Tell(InfoBarSeverity.Success, $"Sent to {email}.");
        }
        catch (Exception ex)
        {
            Tell(InfoBarSeverity.Error, ErrorText.FormatError(ex));
        }
        finally
        {
            SendButton.IsEnabled = true;
        }
    }

    private void Tell(InfoBarSeverity severity, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Message = message;
        StatusBar.IsOpen = true;
    }
}
