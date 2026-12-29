using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed partial class StarredPage : UserControl
{
    private readonly ObservableCollection<DriveItemViewModel> _items = new();
    private DriveVaultService? _vault;
    private bool _loading;

    public StarredPage()
    {
        InitializeComponent();
        StarredListView.ItemsSource = _items;
    }

    public void Initialize(DriveVaultService vault) => _vault = vault;

    public async Task LoadAsync()
    {
        if (_vault is null || _loading)
        {
            return;
        }
        _loading = true;
        RefreshButton.IsEnabled = false;
        PageStatus.IsOpen = false;
        try
        {
            var items = await _vault.ListStarredAsync();
            _items.Clear();
            foreach (var item in items)
            {
                _items.Add(item);
            }
            EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        }
        catch (Exception ex)
        {
            ShowError("Could not load Starred", ex);
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await LoadAsync();

    private async void OnRemoveStarClick(object sender, RoutedEventArgs e)
    {
        if (sender is not Button button ||
            button.DataContext is not DriveItemViewModel item ||
            _vault is null)
        {
            return;
        }
        button.IsEnabled = false;
        try
        {
            await _vault.SetStarredAsync(item.NodeId, false);
            _items.Remove(item);
            EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
            PageStatus.Severity = InfoBarSeverity.Success;
            PageStatus.Title = "Star removed";
            PageStatus.Message = $"{item.Name} is no longer on your Starred page.";
            PageStatus.IsOpen = true;
        }
        catch (Exception ex)
        {
            button.IsEnabled = true;
            ShowError("Could not remove star", ex);
        }
    }

    private void ShowError(string title, Exception ex)
    {
        PageStatus.Severity = InfoBarSeverity.Error;
        PageStatus.Title = title;
        PageStatus.Message = DriveVaultService.FormatError(ex);
        PageStatus.IsOpen = true;
    }
}
