using System;
using System.Collections.Generic;
using System.Threading.Tasks;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Windows.Storage.Pickers;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed partial class ProblemReportDialog : ContentDialog
{
    private readonly ProblemReport _report;
    private readonly WindowId _windowId;

    public ProblemReportDialog(ProblemReport report, WindowId windowId)
    {
        InitializeComponent();
        _report = report;
        _windowId = windowId;
        PreviewText.Text = report.PreviewText;
    }

    /// <summary>Build the cleaned report and show it before anything is saved.</summary>
    public static async Task ShowReportAsync(XamlRoot xamlRoot, WindowId windowId)
    {
        ProblemReport report;
        try
        {
            report = await ProblemReportService.CreateAsync();
        }
        catch (Exception ex)
        {
            var failed = new ContentDialog
            {
                Title = "Problem report",
                Content = ex is InvalidOperationException
                    ? ex.Message
                    : "The problem report could not be created. Try again.",
                CloseButtonText = "Close",
                XamlRoot = xamlRoot,
            };
            await DialogForm.ShowAsync(failed);
            return;
        }

        var dialog = new ProblemReportDialog(report, windowId) { XamlRoot = xamlRoot };
        await DialogForm.ShowAsync(dialog);
    }

    private async void OnSaveClick(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        var deferral = args.GetDeferral();
        args.Cancel = true;
        try
        {
            var picker = new FileSavePicker(_windowId)
            {
                SuggestedFileName = "OpsDeskDrive-problem-report.zip",
            };
            picker.FileTypeChoices.Add("ZIP archive", new List<string> { ".zip" });
            var path = (await picker.PickSaveFileAsync())?.Path;
            if (string.IsNullOrEmpty(path))
            {
                return;
            }

            await ProblemReportService.WriteFileAsync(path, _report.ZipBytes);
            args.Cancel = false;
        }
        catch (Exception)
        {
            StatusBar.Severity = InfoBarSeverity.Error;
            StatusBar.Title = "Could not save";
            StatusBar.Message = "Choose another place and try again.";
            StatusBar.IsOpen = true;
        }
        finally
        {
            deferral.Complete();
        }
    }
}
