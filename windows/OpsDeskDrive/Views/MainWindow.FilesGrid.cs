using Microsoft.UI.Xaml;
using OpsDeskDrive.Services;
using OpsDeskDrive.Views;

namespace OpsDeskDrive;

/// <summary>Connects the grid view to the Files page and remembers the chosen layout.</summary>
public sealed partial class MainWindow
{
    private void InitializeFilesGrid()
    {
        FilesGrid.Initialize(
            _vault,
            _shown,
            FilesListView,
            ViewModeButton,
            _settings,
            Open,
            OnFilesKeyDown,
            OnFileContextRequested,
            OnSessionEnded);
    }

    private void OnViewModeClick(object sender, RoutedEventArgs e)
    {
        FilesGrid.ToggleViewMode();
        AppEventLog.Current.LogSettingChanged(SettingKey.FilesViewMode);
    }
}
