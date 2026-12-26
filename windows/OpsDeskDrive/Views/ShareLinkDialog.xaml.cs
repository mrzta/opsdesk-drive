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
        if (BusyRing.IsActive)
        {
            return;
        }

        var selected = ExpiryComboBox.SelectedItem as ComboBoxItem;
        var days = int.TryParse(selected?.Tag as string, out var parsed) ? parsed : 0;
        long? expiresAt = days == 0
            ? null
            : DateTimeOffset.UtcNow.AddDays(days).ToUnixTimeSeconds();

        BusyRing.IsActive = true;
        IsPrimaryButtonEnabled = false;
        try
        {
            var result = await _vault.ShareFileAsync(_nodeId, expiresAt);
            var package = new DataPackage();
            package.SetText(result.Url);
            Clipboard.SetContent(package);
            ResultText.Text =
                $"Link copied. Anyone with the link can open the file.{Environment.NewLine}{result.Url}";
        }
        catch (Exception ex)
        {
            ResultText.Text = DriveVaultService.FormatError(ex);
        }
        finally
        {
            BusyRing.IsActive = false;
            IsPrimaryButtonEnabled = true;
        }
    }
}
