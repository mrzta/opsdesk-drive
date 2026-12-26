using System;
using System.IO;
using System.Threading.Tasks;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Windowing;
using Microsoft.Windows.Storage.Pickers;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

public sealed partial class RecoveryKeyDialog : ContentDialog
{
    private string _recoveryKey = string.Empty;
    private readonly WindowId _windowId;

    public RecoveryKeyDialog(string recoveryKey, WindowId windowId)
    {
        InitializeComponent();
        _recoveryKey = recoveryKey;
        _windowId = windowId;
        RecoveryKeyText.Text = recoveryKey;
        IsPrimaryButtonEnabled = false;
        // Without a Cancel button, Esc still closes a dialog.
        Closing += (_, args) => args.Cancel = SavedCheckBox.IsChecked != true;
        Closed += (_, _) =>
        {
            _recoveryKey = string.Empty;
            RecoveryKeyText.Text = string.Empty;
        };
    }

    private void OnSavedChanged(object sender, RoutedEventArgs e)
    {
        IsPrimaryButtonEnabled = SavedCheckBox.IsChecked == true;
    }

    private void OnCopyClick(object sender, RoutedEventArgs e)
    {
        try
        {
            var package = new DataPackage();
            package.SetText(_recoveryKey);
            Clipboard.SetContent(package);
            StatusBar.Severity = InfoBarSeverity.Success;
            StatusBar.Title = "Copied";
            StatusBar.Message = "The recovery key is on the clipboard.";
            StatusBar.IsOpen = true;
        }
        catch (Exception ex)
        {
            StatusBar.Severity = InfoBarSeverity.Error;
            StatusBar.Title = "Could not copy";
            StatusBar.Message = ErrorText.FormatError(ex);
            StatusBar.IsOpen = true;
        }
    }

    private async void OnSaveClick(object sender, RoutedEventArgs e)
    {
        try
        {
            var picker = new FileSavePicker(_windowId)
            {
                SuggestedFileName = "OpsDesk-Drive-recovery-key.txt",
            };
            picker.FileTypeChoices.Add("Text File", new List<string> { ".txt" });
            var path = (await picker.PickSaveFileAsync())?.Path;
            if (string.IsNullOrEmpty(path))
            {
                return;
            }

            await File.WriteAllTextAsync(path, _recoveryKey);
            StatusBar.Severity = InfoBarSeverity.Success;
            StatusBar.Title = "Saved";
            StatusBar.Message = "Recovery key saved to a file.";
            StatusBar.IsOpen = true;
        }
        catch (Exception ex)
        {
            StatusBar.Severity = InfoBarSeverity.Error;
            StatusBar.Title = "Could not save";
            StatusBar.Message = ErrorText.FormatError(ex);
            StatusBar.IsOpen = true;
        }
    }
}
