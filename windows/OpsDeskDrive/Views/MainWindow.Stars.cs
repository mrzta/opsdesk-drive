using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;

namespace OpsDeskDrive;

public sealed partial class MainWindow
{
    private async void OnStarClick(object sender, RoutedEventArgs e)
    {
        var selected = Selected;
        if (selected.Count == 0)
        {
            return;
        }

        await RunBusyAsync("Updating star...", async () =>
        {
            foreach (var item in selected)
            {
                await _vault.ToggleStarredAsync(item.NodeId);
            }
            await LoadNodesInternalAsync();
            SetStatus(
                InfoBarSeverity.Success,
                selected.Count == 1 ? "Star updated" : "Stars updated",
                selected.Count == 1
                    ? $"{selected[0].Name} was updated."
                    : $"{selected.Count} items were updated.");
        });
    }
}
