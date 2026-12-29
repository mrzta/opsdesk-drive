using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record SharedLinkRowViewModel(
    string ShareId,
    string FileName,
    long Created,
    long? Expires)
{
    public string CreatedLabel =>
        DateTimeOffset.FromUnixTimeSeconds(Created)
            .ToLocalTime()
            .ToString("yyyy-MM-dd HH:mm");

    public string ExpiresLabel =>
        Expires is null
            ? "No expiry"
            : DateTimeOffset.FromUnixTimeSeconds(Expires.Value)
                .ToLocalTime()
                .ToString("yyyy-MM-dd HH:mm");
}

public sealed partial class SharedLinksPage : UserControl
{
    private readonly ObservableCollection<SharedLinkRowViewModel> _links = new();
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loading;

    public SharedLinksPage()
    {
        InitializeComponent();
        LinksListView.ItemsSource = _links;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public async Task LoadAsync()
    {
        if (_vault is null || _loading)
        {
            return;
        }

        _loading = true;
        RefreshButton.IsEnabled = false;
        try
        {
            var nodes = await _vault.ListNodesAsync();
            var names = nodes.ToDictionary(
                node => node.NodeId,
                node => node.Name,
                StringComparer.Ordinal);
            var shares = await _vault.ListSharesAsync();

            _links.Clear();
            foreach (var share in shares)
            {
                names.TryGetValue(share.NodeId, out var fileName);
                _links.Add(new SharedLinkRowViewModel(
                    share.ShareId,
                    fileName ?? "File unavailable",
                    share.Created,
                    share.Expires));
            }

            EmptyStateText.Visibility = _links.Count == 0
                ? Visibility.Visible
                : Visibility.Collapsed;
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
                return;
            }
            PageStatus.Severity = InfoBarSeverity.Error;
            PageStatus.Title = "Could not load shared links";
            PageStatus.Message = ErrorText.FormatError(ex);
            PageStatus.IsOpen = true;
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
        }
    }

    private async void OnTurnOffClick(object sender, RoutedEventArgs e)
    {
        if (sender is not Button button ||
            button.DataContext is not SharedLinkRowViewModel link ||
            _vault is null)
        {
            return;
        }

        button.IsEnabled = false;
        try
        {
            await _vault.RevokeShareAsync(link.ShareId);
            AppEventLog.Current.LogShareChanged(ShareAction.Removed, ShareTarget.File);
            _links.Remove(link);
            EmptyStateText.Visibility = _links.Count == 0
                ? Visibility.Visible
                : Visibility.Collapsed;
            PageStatus.Severity = InfoBarSeverity.Success;
            PageStatus.Title = "Link turned off";
            PageStatus.Message = $"The link for {link.FileName} no longer works.";
            PageStatus.IsOpen = true;
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
                return;
            }
            AppEventLog.LogActionErrorOrOffline(AppAction.Share, OfflineOperation.VaultRequest, ex);
            button.IsEnabled = true;
            PageStatus.Severity = InfoBarSeverity.Error;
            PageStatus.Title = "Could not turn off link";
            PageStatus.Message = ErrorText.FormatError(ex);
            PageStatus.IsOpen = true;
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await LoadAsync();
    }
}
