using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

/// <summary>The first sign-in, after the starting password of a new server or of an invitation.</summary>
public sealed partial class OwnPasswordDialog : ContentDialog
{
    public OwnPasswordDialog(string username)
    {
        InitializeComponent();
        UsernameText.Text = $"You sign in as {username}";
    }

    /// <summary>For somebody who opened an invitation, and has not typed anything yet.</summary>
    /// <param name="suggested">What whoever invited them calls them, or null.</param>
    public OwnPasswordDialog(string server, string? suggested)
    {
        InitializeComponent();
        Title = "You are invited";
        PrimaryButtonText = "Join";
        IntroText.Text = $"You get a drive of your own on {server}. Choose a password that only you know. Nobody else ever learns it, not even the server.";
        UsernameText.Visibility = Visibility.Collapsed;
        UsernameBox.Visibility = Visibility.Visible;
        UsernameBox.Text = suggested ?? string.Empty;
        // After the dialog has chosen its first field by itself.
        Opened += (_, _) => DispatcherQueue.TryEnqueue(
            Microsoft.UI.Dispatching.DispatcherQueuePriority.Low,
            () => (suggested is null ? (Control)UsernameBox : NewPasswordBox).Focus(FocusState.Programmatic));
    }

    /// <summary>What was typed here, if this asked for it.</summary>
    public string Username => UsernameBox.Text.Trim();

    public string Password => NewPasswordBox.Password;

    public Task<bool> AskAsync(XamlRoot root, Func<Task> submit) =>
        DialogForm.AskAsync(
            this,
            root,
            ProblemBar,
            BusyBar,
            () => UsernameBox.Visibility == Visibility.Visible && Username.Length == 0
                ? "Type a username that you like."
                : DialogForm.CheckNewPassword(NewPasswordBox.Password, ConfirmPasswordBox.Password),
            submit);
}
