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

    /// <summary>From the right-click menu, which says what it does: everything selected gets the same.</summary>
    private async Task StarAsync(bool starred)
    {
        var selected = Selected;
        await RunBusyAsync("Updating star...", async () =>
        {
            foreach (var item in selected.Where(item => item.Starred != starred))
            {
                await _vault.SetStarredAsync(item.NodeId, starred);
            }
            await LoadNodesInternalAsync();
            SetStatus(
                InfoBarSeverity.Success,
                starred ? "Added to Starred" : "Removed from Starred",
                selected.Count == 1 ? selected[0].Name : $"{selected.Count} items");
        });
    }

    private async void OnMakeCopyClick(object sender, RoutedEventArgs e)
    {
        var selected = Selected.Where(item => !item.IsDir).ToList();
        if (selected.Count == 0)
        {
            return;
        }

        await RunBusyAsync(selected.Count == 1 ? "Making a copy" : "Making copies", async () =>
        {
            try
            {
                foreach (var item in selected)
                {
                    await _vault.CopyFileAsync(item.NodeId);
                }
            }
            finally
            {
                // Also after a failure halfway, to show the copies that were made.
                await LoadNodesInternalAsync();
            }
            SetStatus(
                InfoBarSeverity.Success,
                selected.Count == 1 ? "Copy made" : "Copies made",
                selected.Count == 1
                    ? $"A copy of {selected[0].Name} is in the same folder."
                    : $"Copies of {selected.Count} files are in the same folder.");
        });
    }
}
