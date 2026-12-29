using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

public sealed partial class CreateFileRequestDialog : ContentDialog
{
    private readonly DriveVaultService _vault;
    private bool _creating;

    public FileRequestCreatedViewModel? Created { get; private set; }

    public CreateFileRequestDialog(DriveVaultService vault, IReadOnlyList<DriveItemViewModel> folders)
    {
        InitializeComponent();
        _vault = vault;

        foreach (var folder in folders.OrderBy(f => f.Path, StringComparer.CurrentCultureIgnoreCase))
        {
            var label = string.IsNullOrWhiteSpace(folder.Path)
                ? folder.Name
                : folder.Path.Replace("/", " / ");
            FolderComboBox.Items.Add(new ComboBoxItem
            {
                Content = label,
                Tag = folder.NodeId,
            });
        }

        if (FolderComboBox.Items.Count == 0)
        {
            FolderComboBox.Visibility = Visibility.Collapsed;
            NoFoldersText.Visibility = Visibility.Visible;
            FormPanel.Visibility = Visibility.Collapsed;
            IsPrimaryButtonEnabled = false;
        }
        else
        {
            FolderComboBox.SelectedIndex = 0;
        }
    }

    private async void OnCreateClick(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        args.Cancel = true;
        if (_creating)
        {
            return;
        }

        if (FolderComboBox.SelectedItem is not ComboBoxItem { Tag: string folderId } ||
            string.IsNullOrEmpty(folderId))
        {
            ShowProblem("Choose a folder for the files.");
            return;
        }

        var limitProblem = FileRequestRules.CheckLimits(
            MaxFileSizeBox.Value,
            MaxFilesBox.Value,
            out var maxFileBytes,
            out var maxFiles);
        if (limitProblem is not null)
        {
            ShowProblem(limitProblem);
            return;
        }

        var dateProblem = FileRequestRules.CheckEndDate(EndDatePicker.Date, DateTimeOffset.UtcNow);
        if (dateProblem is not null)
        {
            ShowProblem(dateProblem);
            return;
        }

        ProblemBar.IsOpen = false;
        _creating = true;
        BusyBar.Visibility = Visibility.Visible;
        IsPrimaryButtonEnabled = false;
        try
        {
            var result = await _vault.CreateFileRequestAsync(
                folderId,
                maxFileBytes,
                maxFiles,
                FileRequestRules.EndOfDayUnix(EndDatePicker.Date));
            AppEventLog.Current.LogFileRequestChanged(FileRequestAction.Created, 1);
            Created = result;
            LinkBox.Text = result.Url;
            LinkRow.Visibility = Visibility.Visible;
            FolderComboBox.IsEnabled = false;
            EndDatePicker.IsEnabled = false;
            MaxFileSizeBox.IsEnabled = false;
            MaxFilesBox.IsEnabled = false;
            PrimaryButtonText = string.Empty;
            CloseButtonText = "Done";
            ResultText.Text = "Anyone with this link can send files into this folder. Choose Collect files in File requests to save what arrives.";
            OnCopyClick(sender, new RoutedEventArgs());
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.FileRequest, OfflineOperation.VaultRequest, ex);
            ShowProblem(ErrorText.FormatError(ex));
        }
        finally
        {
            _creating = false;
            BusyBar.Visibility = Visibility.Collapsed;
            if (Created is null)
            {
                IsPrimaryButtonEnabled = true;
            }
        }
    }

    private void OnClosing(ContentDialog sender, ContentDialogClosingEventArgs args)
    {
        if (_creating)
        {
            args.Cancel = true;
        }
    }

    private void OnCopyClick(object sender, RoutedEventArgs e)
    {
        try
        {
            var package = new DataPackage();
            package.SetText(LinkBox.Text);
            Clipboard.SetContent(package);
            ResultText.Text = "Link copied. Anyone with this link can send files into the folder.";
        }
        catch
        {
            // Another program can hold the clipboard for a moment.
            ResultText.Text = "Here is the link. Copy it before closing this window.";
        }
    }

    private void ShowProblem(string message)
    {
        ProblemBar.Severity = InfoBarSeverity.Error;
        ProblemBar.Message = message;
        ProblemBar.IsOpen = true;
    }
}
