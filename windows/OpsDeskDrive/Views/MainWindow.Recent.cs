using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive;

public sealed partial class MainWindow
{
    private void InitializeRecentPage()
    {
        RecentPageControl.Initialize(_vault, OnSessionEnded);
        RecentPageControl.OpenRequested += OnRecentOpenRequested;
        RecentPageControl.ShowInFolderRequested += OnRecentShowInFolderRequested;
        StarredPageControl.OpenRequested += OnRecentOpenRequested;
        StarredPageControl.ShowInFolderRequested += OnRecentShowInFolderRequested;
    }

    private async void OnRecentOpenRequested(DriveItemViewModel item)
    {
        if (!item.IsDir)
        {
            Open(item);
            return;
        }
        await ShowRecentFolderAsync(item.NodeId);
    }

    private async void OnRecentShowInFolderRequested(DriveItemViewModel item) =>
        await ShowRecentFolderAsync(item.ParentId);

    private async Task ShowRecentFolderAsync(string? folderId)
    {
        try
        {
            await LoadNodesInternalAsync();
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                OnSessionEnded();
                return;
            }
            SetStatus(InfoBarSeverity.Error, "Could not open the folder", ErrorText.FormatError(ex));
            return;
        }
        MainNavigation.SelectedItem = FilesNavItem;
        ShowPage("Files");
        GoTo(folderId);
    }
}
