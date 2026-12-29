using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

public sealed partial class ShareLinkDialog : ContentDialog
{
    private readonly DriveVaultService _vault;
    private readonly string _nodeId;
    private readonly bool _isDir;
    private string _who = "Anyone who has it can open it, without an account.";

    public ShareLinkDialog(
        string fileName,
        string nodeId,
        bool isDir,
        DriveVaultService vault)
    {
        InitializeComponent();
        _nodeId = nodeId;
        _isDir = isDir;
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
            var result = await _vault.ShareAsync(_nodeId, _isDir, expiresAt, password);
            AppEventLog.Current.LogShareChanged(
                ShareAction.Created,
                _isDir ? ShareTarget.Folder : ShareTarget.File,
                hasExpiry: expiresAt.HasValue,
                hasPassword: password is not null);
            LinkBox.Text = result.Url;
            LinkRow.Visibility = Visibility.Visible;
            if (password is not null)
            {
                _who = "It opens only with the password. Send that separately.";
            }

            // One link is enough: more of them would only have to be turned off one by one.
            ExpiryComboBox.IsEnabled = false;
            PrimaryButtonText = string.Empty;
            CloseButtonText = "Done";
            OnCopyClick(sender, new RoutedEventArgs());
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.Share, OfflineOperation.VaultRequest, ex);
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
            ResultText.Text = "Link copied. " + _who;
        }
        catch
        {
            // Another program can hold the clipboard for a moment.
            ResultText.Text = "Here is the link. " + _who;
        }
    }
}
