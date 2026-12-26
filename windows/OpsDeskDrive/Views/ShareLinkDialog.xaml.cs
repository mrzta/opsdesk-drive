using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

public sealed partial class ShareLinkDialog : ContentDialog
{
    private readonly DriveVaultService _vault;
    private readonly string _nodeId;

    public ShareLinkDialog(
        string fileName,
        string nodeId,
        DriveVaultService vault)
    {
        InitializeComponent();
        _nodeId = nodeId;
        _vault = vault;
        FileNameText.Text = fileName;
    }

    private async void OnCreateLinkClick(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        args.Cancel = true;
        if (BusyBar.Visibility == Visibility.Visible)
        {
            return;
        }

        var selected = ExpiryComboBox.SelectedItem as ComboBoxItem;
        var days = int.TryParse(selected?.Tag as string, out var parsed) ? parsed : 0;
        long? expiresAt = days == 0
            ? null
            : DateTimeOffset.UtcNow.AddDays(days).ToUnixTimeSeconds();
        var password = string.IsNullOrEmpty(LinkPasswordBox.Password)
            ? null
            : LinkPasswordBox.Password;

        BusyBar.Visibility = Visibility.Visible;
        IsPrimaryButtonEnabled = false;
        try
        {
            var result = await _vault.ShareFileAsync(_nodeId, expiresAt, password);
            LinkBox.Text = result.Url;
            LinkRow.Visibility = Visibility.Visible;
            ResultText.Text = password is null
                ? "Link copied. Anyone with the link can open the shared item."
                : "Link copied. The password is required to open the shared item.";
            // One link is enough: more of them would only have to be turned off one by one.
            ExpiryComboBox.IsEnabled = false;
            PrimaryButtonText = string.Empty;
            CloseButtonText = "Done";
            OnCopyClick(sender, new RoutedEventArgs());
        }
        catch (Exception ex)
        {
            ResultText.Text = ErrorText.FormatError(ex);
        }
        finally
        {
            BusyBar.Visibility = Visibility.Collapsed;
            IsPrimaryButtonEnabled = true;
        }
    }

    private void OnCopyClick(object sender, RoutedEventArgs e)
    {
        try
        {
            var package = new DataPackage();
            package.SetText(LinkBox.Text);
            Clipboard.SetContent(package);
            ResultText.Text = "Link copied. Anyone who has it can open the file, without an account.";
        }
        catch
        {
            // Another program can hold the clipboard for a moment.
            ResultText.Text = "Here is the link. Anyone who has it can open the file, without an account.";
        }
    }
}
