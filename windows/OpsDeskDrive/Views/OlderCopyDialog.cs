using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace OpsDeskDrive.Views;

/// <summary>For when the server shows an older copy of the drive than this PC has seen.</summary>
internal static class OlderCopyDialog
{
    public static async Task<bool> AskAsync(XamlRoot root)
    {
        var dialog = new ContentDialog
        {
            Title = "The server went back in time",
            Content = new TextBlock
            {
                Text = "It is showing an older copy of your drive than this PC has seen, so newer files may be " +
                    "missing. Nothing was changed.\n\nGo on only if you know that the server was restored from a " +
                    "backup. What is newer in the synced folder of this PC is then stored again, if it is not only " +
                    "online. If you locked out a lost device since that backup was made, do that again afterwards.",
                TextWrapping = TextWrapping.Wrap,
            },
            PrimaryButtonText = "Go on with the older copy",
            CloseButtonText = "Not now",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = root,
        };
        return await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary;
    }
}
