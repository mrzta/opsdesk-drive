using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record DetailsLinkRow(string ShareId, string Label, string DatesLabel);

public sealed record DetailsVersionRow(string Label, string SizeLabel, string DatesLabel);

public sealed partial class DetailsPane : UserControl
{
    private const int RecentVersionCount = 3;

    private readonly ObservableCollection<DetailsLinkRow> _links = new();
    private readonly ObservableCollection<DetailsVersionRow> _versions = new();
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private int _loadId;

    public event EventHandler? CloseRequested;

    public DetailsPane()
    {
        InitializeComponent();
        LinksList.ItemsSource = _links;
        VersionsList.ItemsSource = _versions;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public void ShowSelection(IReadOnlyList<DriveItemViewModel> selected, IReadOnlyList<DriveItemViewModel> all)
    {
        var loadId = ++_loadId;
        StatusBar.IsOpen = false;
        if (selected.Count == 0)
        {
            ShowEmpty();
            return;
        }
        if (selected.Count > 1)
        {
            ShowMultiple(selected);
            return;
        }
        _ = ShowSingleAsync(selected[0], all, loadId);
    }

    private void ShowEmpty()
    {
        SetBusy(false);
        SinglePanel.Visibility = Visibility.Collapsed;
        MultiPanel.Visibility = Visibility.Collapsed;
        EmptyStateText.Visibility = Visibility.Visible;
        _links.Clear();
        _versions.Clear();
    }

    private void ShowMultiple(IReadOnlyList<DriveItemViewModel> selected)
    {
        SetBusy(false);
        EmptyStateText.Visibility = Visibility.Collapsed;
        SinglePanel.Visibility = Visibility.Collapsed;
        MultiPanel.Visibility = Visibility.Visible;
        _links.Clear();
        _versions.Clear();

        MultiTitleText.Text = $"{selected.Count} items selected";
        var files = 0;
        var folders = 0;
        ulong total = 0;
        foreach (var item in selected)
        {
            if (item.IsDir)
            {
                folders++;
            }
            else
            {
                files++;
                total = SaturatingAdd(total, item.SizeBytes);
            }
        }

        var parts = new List<string>();
        if (files > 0)
        {
            parts.Add(files == 1 ? "1 file" : $"{files} files");
        }
        if (folders > 0)
        {
            parts.Add(folders == 1 ? "1 folder" : $"{folders} folders");
        }
        MultiBreakdownText.Text = string.Join(", ", parts);
        TotalSizeText.Text = PresentationFormat.FormatBytes(total);
    }

    private async Task ShowSingleAsync(
        DriveItemViewModel item,
        IReadOnlyList<DriveItemViewModel> all,
        int loadId)
    {
        EmptyStateText.Visibility = Visibility.Collapsed;
        MultiPanel.Visibility = Visibility.Collapsed;
        SinglePanel.Visibility = Visibility.Visible;

        ItemIcon.Glyph = item.IconGlyph;
        ItemIcon.Foreground = item.IconBrush;
        ItemNameText.Text = item.Name;
        TypeText.Text = item.KindLabel;
        SizeText.Text = item.FormattedSize;
        ModifiedText.Text = PresentationFormat.FormatUnixDate(item.UpdatedAtUnix);
        PlaceText.Text = FormatPlace(item, all);
        StarText.Text = "Checking...";
        StarIcon.Opacity = 0.4;

        _links.Clear();
        _versions.Clear();
        LinksEmptyText.Text = "Loading...";
        LinksEmptyText.Visibility = Visibility.Visible;
        VersionsEmptyText.Text = "Loading...";
        VersionsEmptyText.Visibility = Visibility.Visible;
        SetBusy(true);

        if (_vault is null)
        {
            SetBusy(false);
            StarText.Text = "Unavailable";
            LinksEmptyText.Text = "Shared links are not available.";
            VersionsEmptyText.Text = "Versions are not available.";
            return;
        }

        var sharesTask = _vault.ListSharesAsync();
        var starTask = _vault.IsStarredAsync(item.NodeId);
        var versionsTask = item.IsDir
            ? Task.FromResult<IReadOnlyList<FileVersionViewModel>>([])
            : _vault.ListVersionsAsync(item.NodeId);
        try
        {
            await Task.WhenAll(sharesTask, starTask, versionsTask);
        }
        catch (Exception ex)
        {
            if (loadId != _loadId)
            {
                return;
            }
            SetBusy(false);
            if (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
                return;
            }
            StarText.Text = "Unavailable";
            LinksEmptyText.Text = "Could not load shared links.";
            VersionsEmptyText.Text = item.IsDir ? "Folders do not keep versions." : "Could not load versions.";
            ShowStatus(InfoBarSeverity.Error, "Could not load details", ErrorText.FormatError(ex));
            return;
        }
        if (loadId != _loadId)
        {
            return;
        }
        SetBusy(false);

        var starred = await starTask;
        StarText.Text = starred ? "Starred" : "Not starred";
        StarIcon.Opacity = starred ? 1 : 0.4;

        foreach (var share in await sharesTask)
        {
            if (!string.Equals(share.NodeId, item.NodeId, StringComparison.Ordinal))
            {
                continue;
            }
            _links.Add(new DetailsLinkRow(
                share.ShareId,
                "Anyone with the link can open it.",
                FormatShareDates(share)));
        }
        LinksEmptyText.Text = "No shared links for this item.";
        LinksEmptyText.Visibility = _links.Count == 0 ? Visibility.Visible : Visibility.Collapsed;

        if (item.IsDir)
        {
            VersionsEmptyText.Text = "Folders do not keep versions.";
            VersionsEmptyText.Visibility = Visibility.Visible;
            return;
        }

        var earlier = await versionsTask;
        _versions.Add(new DetailsVersionRow(
            "Current version",
            item.FormattedSize,
            $"Modified {PresentationFormat.FormatUnixDate(item.UpdatedAtUnix)}"));
        foreach (var version in earlier.OrderByDescending(v => v.Version).Take(RecentVersionCount))
        {
            _versions.Add(new DetailsVersionRow(
                $"Version {version.Version}",
                PresentationFormat.FormatBytes(version.SizeBytes),
                $"Replaced {PresentationFormat.FormatUnixDate(version.ReplacedAtUnix)}"));
        }
        VersionsEmptyText.Text = earlier.Count == 0
            ? "No earlier versions."
            : earlier.Count > RecentVersionCount
                ? $"Showing the {RecentVersionCount} most recent earlier versions."
                : string.Empty;
        VersionsEmptyText.Visibility = VersionsEmptyText.Text.Length == 0
            ? Visibility.Collapsed
            : Visibility.Visible;
    }

    private async void OnTurnOffLinkClick(object sender, RoutedEventArgs e)
    {
        if (sender is not Button button ||
            button.DataContext is not DetailsLinkRow row ||
            _vault is null)
        {
            return;
        }

        button.IsEnabled = false;
        StatusBar.IsOpen = false;
        try
        {
            await _vault.RevokeShareAsync(row.ShareId);
            _links.Remove(row);
            LinksEmptyText.Text = "No shared links for this item.";
            LinksEmptyText.Visibility = _links.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
            ShowStatus(InfoBarSeverity.Success, "Link turned off", "The shared link no longer works.");
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
                return;
            }
            button.IsEnabled = true;
            ShowStatus(InfoBarSeverity.Error, "Could not turn off link", ErrorText.FormatError(ex));
        }
    }

    private void OnCloseClick(object sender, RoutedEventArgs e) =>
        CloseRequested?.Invoke(this, EventArgs.Empty);

    private void SetBusy(bool busy)
    {
        BusyRing.IsActive = busy;
        BusyRing.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
    }

    private void ShowStatus(InfoBarSeverity severity, string title, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Title = title;
        StatusBar.Message = message;
        StatusBar.IsOpen = true;
    }

    private static string FormatPlace(DriveItemViewModel item, IReadOnlyList<DriveItemViewModel> all)
    {
        var byId = new Dictionary<string, DriveItemViewModel>(StringComparer.Ordinal);
        foreach (var each in all)
        {
            byId[each.NodeId] = each;
        }

        var names = new List<string>();
        var visited = new HashSet<string>(StringComparer.Ordinal);
        var parentId = item.ParentId;
        while (parentId is not null &&
               names.Count < 100 &&
               visited.Add(parentId) &&
               byId.TryGetValue(parentId, out var parent))
        {
            names.Add(parent.Name);
            parentId = parent.ParentId;
        }
        names.Reverse();
        names.Insert(0, "My Drive");
        return string.Join(" / ", names);
    }

    private static string FormatShareDates(SharedLinkViewModel share)
    {
        var created = $"Created {PresentationFormat.FormatUnixDate(share.Created)}";
        var expires = share.Expires is long expiresAt
            ? $"Expires {PresentationFormat.FormatUnixDate(expiresAt)}"
            : "No expiry";
        return $"{created} \u00B7 {expires}";
    }

    private static ulong SaturatingAdd(ulong left, ulong right) =>
        left > ulong.MaxValue - right ? ulong.MaxValue : left + right;
}
