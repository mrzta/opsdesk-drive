using Microsoft.UI.Xaml;

namespace OpsDeskDrive;

public sealed partial class MainWindow
{
    private async void OnCleanUpClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected)
        {
            return;
        }
        MainNavigation.SelectedItem = null;
        ShowPage("CleanUp");
        await CleanUpPageControl.LoadAsync();
    }
}
