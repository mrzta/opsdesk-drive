using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record ActivityRowViewModel(
    string Kind,
    string Name,
    bool IsDir,
    long TimestampUnix,
    bool ShowDayHeader,
    string DayLabel)
{
    public string IconGlyph => IsDir ? "\uE8B7" : "\uE8A5";

    public string ActionLabel => Kind switch
    {
        "added" => "Added",
        "moved" => "Moved",
        "deleted" => "Deleted",
        "restored" => "Restored",
        _ => "Changed",
    };

    public string Summary => $"{ActionLabel} {Name}";

    public string TimeLabel =>
        DateTimeOffset.FromUnixTimeSeconds(TimestampUnix)
            .ToLocalTime()
            .ToString("HH:mm");

    public Visibility DayHeaderVisibility =>
        ShowDayHeader ? Visibility.Visible : Visibility.Collapsed;
}

public sealed partial class ActivityPage : UserControl
{
    private const uint PageSize = 50;
    private readonly ObservableCollection<ActivityRowViewModel> _rows = new();
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loading;
    private bool _hasMore;
    private long? _nextBeforeSeq;
    private DateTime? _lastDay;

    public ActivityPage()
    {
        InitializeComponent();
        ActivityListView.ItemsSource = _rows;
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

        _rows.Clear();
        _lastDay = null;
        _nextBeforeSeq = null;
        _hasMore = false;
        PageStatus.IsOpen = false;
        await RunLoadAsync();
    }

    private async Task RunLoadAsync()
    {
        _loading = true;
        RefreshButton.IsEnabled = false;
        UpdateLoadMore();
        try
        {
            await AppendPageAsync();
        }
        catch (Exception ex)
        {
            ShowError("Could not load activity", ex);
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
            EmptyStateText.Visibility = _rows.Count == 0
                ? Visibility.Visible
                : Visibility.Collapsed;
            UpdateLoadMore();
        }
    }

    private async Task AppendPageAsync()
    {
        if (_vault is null)
        {
            return;
        }

        var page = await _vault.ListActivityAsync(PageSize, _nextBeforeSeq);
        foreach (var item in page.Entries)
        {
            var day = DateTimeOffset.FromUnixTimeSeconds(item.TimestampUnix)
                .ToLocalTime()
                .Date;
            var showHeader = _lastDay != day;
            if (showHeader)
            {
                _lastDay = day;
            }
            _rows.Add(new ActivityRowViewModel(
                item.Kind,
                item.Name,
                item.IsDir,
                item.TimestampUnix,
                showHeader,
                DayLabel(day)));
        }
        _nextBeforeSeq = page.NextBeforeSeq;
        _hasMore = page.HasMore && page.NextBeforeSeq is not null;
    }

    private async Task LoadMoreAsync()
    {
        if (_vault is null || _loading || !_hasMore)
        {
            return;
        }
        await RunLoadAsync();
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await LoadAsync();
    }

    private async void OnLoadMoreClick(object sender, RoutedEventArgs e)
    {
        await LoadMoreAsync();
    }

    private void UpdateLoadMore()
    {
        LoadMoreButton.Visibility = _hasMore ? Visibility.Visible : Visibility.Collapsed;
        LoadMoreButton.IsEnabled = !_loading && _hasMore && _nextBeforeSeq is not null;
    }

    private void ShowError(string title, Exception ex)
    {
        if (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
            return;
        }

        PageStatus.Severity = InfoBarSeverity.Error;
        PageStatus.Title = title;
        PageStatus.Message = DriveVaultService.FormatError(ex);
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
