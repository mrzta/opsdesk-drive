using System.Diagnostics;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>
/// Signs in a device with a QR code instead of the password. On the sign-in page this PC shows one, which a phone
/// that is signed in scans. On the Devices page it is the other way round: a new device scans it, and this PC
/// says yes. Both show the same digits meanwhile.
/// </summary>
public sealed partial class DeviceLinkDialog : ContentDialog
{
    private const int CodeSize = 220;
    private static readonly TimeSpan AskEvery = TimeSpan.FromSeconds(2);

    private readonly CancellationTokenSource _closed = new();
    private bool _lettingIn;

    public DeviceLinkDialog()
    {
        InitializeComponent();
        AccessibilityService.Configure(this);
        Closed += (_, _) => _closed.Cancel();
        // Otherwise it would look like a no, and the device would be in.
        Closing += (_, args) => args.Cancel = _lettingIn;
    }

    /// <summary>For this PC, which is new. Null if nobody said yes.</summary>
    internal async Task<LinkedSignIn?> SignInAsync(XamlRoot root, string server, Func<Task<IDeviceLinkWait>> ask)
    {
        XamlRoot = root;
        Title = "Sign in with your phone";
        IntroText.Text = "On a phone that is signed in, open OpsDesk Drive, choose Devices and then Add a computer. Hold it up to this code.";
        NoteText.Text = "The code works once, for five minutes. Without such a phone, sign in with your password.";
        LinkedSignIn? result = null;
        var showing = DialogForm.ShowAsync(this);
        await RunAsync(async () =>
        {
            using var wait = await ask();
            ShowCode(wait.Text);
            ShowDigits("Your phone has to show the same digits:", wait.Digits);
            var linked = await AnswerAsync(wait.GoodFor, wait.CollectAsync);
            if (await IsMineAsync(linked.Username, server))
            {
                result = linked;
                Hide();
            }
            else
            {
                await wait.TurnDownAsync();
            }
        });
        await showing;
        return result;
    }

    /// <summary>
    /// Asks every two seconds until there is an answer. Each code works only once, so a connection that is gone for
    /// a moment does not end it.
    /// </summary>
    private async Task<T> AnswerAsync<T>(TimeSpan goodFor, Func<Task<T?>> question) where T : class
    {
        var since = Stopwatch.StartNew();
        while (true)
        {
            await Task.Delay(AskEvery, _closed.Token);
            try
            {
                if (await question() is { } answer)
                {
                    return answer;
                }
            }
            catch (Exception ex) when (DeviceLinkProblem.MayPass(ex) && since.Elapsed < goodFor)
            {
                // Asks again.
            }
        }
    }

    /// <summary>
    /// Whoever has the code could be somebody else, who wants this PC to store its files in an account of theirs.
    /// </summary>
    private async Task<bool> IsMineAsync(string username, string server)
    {
        var answer = new TaskCompletionSource<bool>();
        using var closed = _closed.Token.Register(() => answer.TrySetResult(false));
        QrHolder.Content = null;
        DigitsPanel.Visibility = Visibility.Collapsed;
        Title = "Is this your account?";
        IntroText.Text = $"{(username.Length == 0 ? "No username" : username)}\non {server}";
        NoteText.Text = "Whatever you store on this PC goes into it.";
        PrimaryButtonText = "Yes, sign in";
        CloseButtonText = "No";
        PrimaryButtonClick += (_, args) =>
        {
            args.Cancel = true;
            answer.TrySetResult(true);
        };
        return await answer.Task;
    }

    /// <summary>For a new device, which this PC lets in. True once it was, and null if it may have been.</summary>
    internal async Task<bool?> AddAsync(XamlRoot root, IDeviceLinkOffer offer)
    {
        XamlRoot = root;
        Title = "Add a device";
        IntroText.Text = "Install OpsDesk Drive on the new phone and open it. There, choose Scan a code instead, and hold it up to this.";
        NoteText.Text = "The code works once, for five minutes. For a new PC, choose \"Sign in with your phone\" there.";
        bool? done = false;
        var unanswered = false;
        PrimaryButtonClick += async (_, args) =>
        {
            // Stays open until it is known whether it worked.
            args.Cancel = true;
            IsPrimaryButtonEnabled = false;
            _lettingIn = true;
            try
            {
                await offer.ApproveAsync(DigitsText.Text, PasswordBox.Password);
                done = true;
            }
            catch (Exception ex) when (DeviceLinkProblem.IsOver(ex))
            {
                if (unanswered)
                {
                    done = null;
                }
                else
                {
                    End(ex);
                }
            }
            catch (Exception ex)
            {
                unanswered |= DeviceLinkProblem.MayPass(ex);
                Tell(ErrorText.FormatError(ex));
                // It may only have been a typing mistake.
                IsPrimaryButtonEnabled = true;
            }
            finally
            {
                _lettingIn = false;
            }
            if (done is not false)
            {
                Hide();
            }
        };
        PasswordBox.PasswordChanged += (_, _) => IsPrimaryButtonEnabled = PasswordBox.Password.Length > 0 && !_lettingIn;
        var showing = DialogForm.ShowAsync(this);
        await RunAsync(async () =>
        {
            var (text, goodFor) = await offer.StartAsync();
            ShowCode(text);
            var digits = await AnswerAsync(goodFor, offer.DigitsAsync);
            QrHolder.Content = null;
            IntroText.Text = "A device wants to sign in to your drive.";
            ShowDigits("Does the new device show the same digits?", digits);
            NoteText.Text = "Only say yes if it is in front of you. It then sees all of your files. You can sign it out here at any time.";
            PasswordBox.Visibility = Visibility.Visible;
            IsPrimaryButtonEnabled = false;
            PrimaryButtonText = "Yes, let it in";
            CloseButtonText = "No";
            // For Enter after the password. Without one, the button is off.
            DefaultButton = ContentDialogButton.Primary;
        });
        await showing;
        // A yes that got no answer may have let the device in, unless it is taken back in time.
        if (done is false && !await offer.RefuseAsync() && unanswered)
        {
            return null;
        }
        return done;
    }

    private async Task RunAsync(Func<Task> work)
    {
        BusyRing.IsActive = true;
        try
        {
            await work();
        }
        catch (OperationCanceledException)
        {
            // Closed.
        }
        catch (Exception ex)
        {
            End(ex);
        }
        finally
        {
            Quiet();
        }
    }

    /// <summary>Nothing more comes of this code, so only the reason stays.</summary>
    private void End(Exception problem)
    {
        QrHolder.Content = null;
        IntroText.Visibility = DigitsPanel.Visibility = PasswordBox.Visibility = NoteText.Visibility = Visibility.Collapsed;
        PrimaryButtonText = string.Empty;
        CloseButtonText = "Close";
        Tell(DeviceLinkProblem.Describe(problem));
    }

    private void Quiet()
    {
        BusyRing.IsActive = false;
        BusyRing.Visibility = Visibility.Collapsed;
    }

    private void ShowCode(string text)
    {
        Quiet();
        QrHolder.Content = QrCodeView.For(text, CodeSize, "QR code for signing in a device");
    }

    private void ShowDigits(string label, string digits)
    {
        DigitsLabel.Text = label;
        DigitsText.Text = digits;
        AutomationProperties.SetName(DigitsText, $"{label} {digits}");
        DigitsPanel.Visibility = Visibility.Visible;
    }

    private void Tell(string problem)
    {
        StatusBar.Severity = InfoBarSeverity.Error;
        StatusBar.Message = problem;
        StatusBar.IsOpen = true;
    }
}
