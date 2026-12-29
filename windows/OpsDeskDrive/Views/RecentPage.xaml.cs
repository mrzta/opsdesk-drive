using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record RecentRowViewModel(
    DriveItemViewModel Item,
    bool ShowDayHeader,
    string DayLabel,
    string Location)
{
    public string Name => Item.Name;

    public string IconGlyph => Item.IconGlyph;

    public SolidColorBrush IconBrush => Item.IconBrush;

    public bool CanPreview => !Item.IsDir;

    public string TimeLabel =>
        DateTimeOffset.FromUnixTimeSeconds(Item.UpdatedAtUnix)
            .ToLocalTime()
            .ToString("HH:mm");

    public string DetailText => Item.IsDir
        ? $"{TimeLabel}  ·  {Location}"
        : $"{TimeLabel}  ·  {Location}  ·  {Item.FormattedSize}";

    public Visibility DayHeaderVisibility =>
        ShowDayHeader ? Visibility.Visible : Visibility.Collapsed;
}

public sealed partial class RecentPage : UserControl
{
    private readonly ObservableCollection<RecentRowViewModel> _rows = new();
    private IReadOnlyList<DriveItemViewModel> _nodes = [];
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loading;

    public event Action<DriveItemViewModel>? OpenRequested;

    public event Action<DriveItemViewModel>? ShowInFolderRequested;

    public RecentPage()
    {
        InitializeComponent();
        RecentListView.ItemsSource = _rows;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public void Clear()
    {
        _nodes = [];
        _rows.Clear();
        EmptyState.Visibility = Visibility.Visible;
        PageStatus.IsOpen = false;
    }

    public async Task LoadAsync()
    {
        if (_vault is null || _loading)
        {
            return;
        }

        _loading = true;
        RefreshButton.IsEnabled = false;
        BusyRing.IsActive = true;
        BusyRing.Visibility = Visibility.Visible;
        PageStatus.IsOpen = false;
        try
        {
            var nodes = await _vault.ListNodesAsync();
            _nodes = nodes;
            ShowNodes(nodes);
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                Clear();
                _sessionEnded?.Invoke();
                return;
            }
            SetStatus(InfoBarSeverity.Error, "Could not load recent files", ErrorText.FormatError(ex));
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
            BusyRing.IsActive = false;
            BusyRing.Visibility = Visibility.Collapsed;
        }
    }

    private void ShowNodes(IReadOnlyList<DriveItemViewModel> nodes)
    {
        var byId = new Dictionary<string, DriveItemViewModel>(StringComparer.Ordinal);
        foreach (var node in nodes)
        {
            byId[node.NodeId] = node;
        }

        _rows.Clear();
        DateTime? lastDay = null;
        foreach (var item in nodes
            .OrderByDescending(i => i.UpdatedAtUnix)
            .ThenBy(i => i.Name, StringComparer.CurrentCultureIgnoreCase))
        {
            var day = DateTimeOffset.FromUnixTimeSeconds(item.UpdatedAtUnix).ToLocalTime().Date;
            var showHeader = lastDay != day;
            if (showHeader)
            {
                lastDay = day;
            }
            _rows.Add(new RecentRowViewModel(
                item,
                showHeader,
                DayLabel(day),
                ResolveLocation(item, byId)));
        }

        EmptyState.Visibility = _rows.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    /// <summary>Folder names come from the loaded, decrypted list on this device.</summary>
    private static string ResolveLocation(
        DriveItemViewModel item,
        IReadOnlyDictionary<string, DriveItemViewModel> byId)
    {
        var parts = new List<string>();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        var parent = item.ParentId;
        while (parent is not null && seen.Add(parent) && byId.TryGetValue(parent, out var folder))
        {
            parts.Insert(0, folder.Name);
            parent = folder.ParentId;
        }
        parts.Insert(0, "My Drive");
        return string.Join(" / ", parts);
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await LoadAsync();

    private void OnOpenClick(object sender, RoutedEventArgs e)
    {
        if (RowFrom(sender) is { } row)
        {
            OpenRequested?.Invoke(row.Item);
        }
    }

    private async void OnPreviewClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || RowFrom(sender) is not { } row)
        {
            return;
        }
        if (row.Item.IsDir)
        {
            SetStatus(InfoBarSeverity.Informational, "Nothing to preview", "Open the folder to see what is inside.");
            return;
        }
        await PreviewDialog.OpenAsync(_vault, _nodes, row.Item.NodeId, XamlRoot);
    }

    private void OnShowInFolderClick(object sender, RoutedEventArgs e)
    {
        if (RowFrom(sender) is { } row)
        {
            ShowInFolderRequested?.Invoke(row.Item);
        }
    }

    private async void OnShareClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || RowFrom(sender) is not { } row)
        {
            return;
        }
        await DialogForm.ShowAsync(new ShareLinkDialog(
            row.Item.Name,
            row.Item.NodeId,
            row.Item.IsDir,
            _vault) { XamlRoot = XamlRoot });
    }

    private static RecentRowViewModel? RowFrom(object sender) =>
        (sender as FrameworkElement)?.DataContext as RecentRowViewModel;

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        PageStatus.Severity = severity;
        PageStatus.Title = title;
        PageStatus.Message = message;
        PageStatus.IsOpen = true;
    }

    private static string DayLabel(DateTime day)
    {
        var today = DateTimeOffset.Now.Date;
        if (day == today)
        {
            return "Today";
        }
        if (day == today.AddDays(-1))
        {
            return "Yesterday";
        }
        return day.ToString("dddd, MMMM d, yyyy");
    }
}
