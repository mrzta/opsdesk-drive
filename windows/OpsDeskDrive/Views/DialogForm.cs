using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>
/// Shows a dialog that stays open until what it asks for has worked, so that nothing has to be
/// typed again because of a mistake.
/// </summary>
internal static class DialogForm
{
    public const int ShortestPassword = 12;
    private static readonly object DialogGate = new();
    private static bool _dialogOpen;

    /// <summary>Only one can be open at a time.</summary>
    public static bool IsOpen
    {
        get
        {
            lock (DialogGate)
            {
                return _dialogOpen;
            }
        }
    }

    public static async Task<ContentDialogResult> ShowAsync(ContentDialog dialog)
    {
        lock (DialogGate)
        {
            if (_dialogOpen)
            {
                return ContentDialogResult.None;
            }
            _dialogOpen = true;
        }

        try
        {
            return await dialog.ShowAsync();
        }
        finally
        {
            lock (DialogGate)
            {
                _dialogOpen = false;
            }
        }
    }

    /// <param name="check">What is missing or wrong with the input, or null.</param>
    /// <returns>Whether it worked, rather than being cancelled.</returns>
    public static async Task<bool> AskAsync(
        ContentDialog dialog,
        XamlRoot root,
        InfoBar problem,
        ProgressBar busy,
        Func<string?> check,
        Func<Task> submit)
    {
        var done = false;
        var running = false;
        AccessibilityService.Configure(dialog);

        void Report(string message)
        {
            problem.Severity = InfoBarSeverity.Error;
            problem.Message = message;
            problem.IsOpen = true;
        }

        dialog.PrimaryButtonClick += async (_, args) =>
        {
            args.Cancel = true;
            if (running)
            {
                return;
            }
            problem.IsOpen = false;
            if (check() is { } missing)
            {
                Report(missing);
                return;
            }

            running = true;
            busy.Visibility = Visibility.Visible;
            dialog.IsPrimaryButtonEnabled = false;
            try
            {
                await submit();
                done = true;
            }
            catch (Exception ex)
            {
                Report(DriveVaultService.IsUnauthorized(ex)
                    ? "That is not right. Check what you typed and try again."
                    : ErrorText.FormatError(ex));
            }
            finally
            {
                running = false;
                busy.Visibility = Visibility.Collapsed;
                dialog.IsPrimaryButtonEnabled = true;
            }
            if (done)
            {
                dialog.Hide();
            }
        };
        // Leaving halfway would hide whether it worked.
        dialog.Closing += (_, args) => args.Cancel = running;

        dialog.XamlRoot = root;
        await ShowAsync(dialog);
        return done;
    }

    public static string? CheckNewPassword(string password, string again) =>
        password.Length < ShortestPassword ? $"Use at least {ShortestPassword} characters for the new password."
        : password != again ? "The two new passwords are not the same."
        : null;
}
