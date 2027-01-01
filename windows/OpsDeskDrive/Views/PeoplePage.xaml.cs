using System.Collections.ObjectModel;
using System.ComponentModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed partial class PersonRow : INotifyPropertyChanged
{
    internal PersonRow(PersonSummary person, string status) => (Person, Status) = (person, status);

    public event PropertyChangedEventHandler? PropertyChanged;

    internal PersonSummary Person { get; private set; }
    public string Status { get; private set; }
    public string Name => Person.Name ?? "Name cannot be read";
    public string Details => PeopleFormat.Details(Person);
    public string MenuName => $"What to do with {Name}";

    /// <summary>The same person, as the server knows them now.</summary>
    internal void Update(PersonSummary person, string status)
    {
        if (person == Person && status == Status)
        {
            return;
        }
        (Person, Status) = (person, status);
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(string.Empty));
    }
}

/// <summary>
/// For the admin: whether the server is well, what it says about itself when looked at closer, who is
/// on it, and how it sends email. While somebody can see the page it asks the server again every few
/// seconds, and changes only what differs. It keeps nothing on this PC.
/// </summary>
public sealed partial class PeoplePage : UserControl
{
    /// <summary>How much of what happened shows before somebody asks for all of it.</summary>
    private const int FewEvents = 6;

    private readonly ObservableCollection<PersonRow> _people = [];
    private readonly ConsolePolling _polling = new();
    private readonly DispatcherTimer _timer = new() { Interval = ConsolePolling.Every };
    private readonly Dictionary<string, ConsoleSectionView> _sections = [];
    private readonly List<InfoBar> _problems = [];
    private readonly List<Border> _bars = [];
    private DriveVaultService? _vault;
    private Func<string>? _serverUrl;
    private ServerHealth? _health;
    /// <summary>Whether the server was asked about its health at all: an older one has none to tell.</summary>
    private bool _healthAsked;
    private ServerStats? _stats;
    private MailSettings? _mail;
    private bool _loading;
    private bool _again;
    private bool _sample;
    private bool _drawing;
    private bool _allEvents;
    private bool _toldOfFailure;
    private string? _eventsShown;
    private int _account;

    public PeoplePage()
    {
        InitializeComponent();
        PeopleListView.ItemsSource = _people;
        _timer.Tick += (_, _) => OnTick();
        Unloaded += (_, _) => _timer.Stop();
    }

    public void Initialize(DriveVaultService vault, Func<string> serverUrl)
    {
        _vault = vault;
        _serverUrl = serverUrl;
    }

    /// <summary>Nothing of one server may be seen after signing in to another, or after signing out.</summary>
    public void Clear()
    {
        _account++;
        _timer.Stop();
        _polling.Show(signedIn: false);
        _polling.Forget();
        _people.Clear();
        (_health, _healthAsked, _stats, _mail) = (null, false, null, null);
        _toldOfFailure = false;
        _allEvents = false;
        foreach (var section in _sections.Values)
        {
            section.IsOpen = false;
        }
        PageStatus.IsOpen = false;
        ServerTab.IsSelected = true;
        Render();
    }

    /// <summary>Called when the page is opened or left.</summary>
    public void SetVisible(bool visible)
    {
        Visibility = visible ? Visibility.Visible : Visibility.Collapsed;
        Watch(page: visible);
    }

    /// <summary>Called when the window is minimised, hidden or shown again.</summary>
    public void SetWindowVisible(bool visible) => Watch(window: visible);

    private void Watch(bool? page = null, bool? window = null)
    {
        var start = _polling.Show(page, window, signedIn: !_sample && _vault?.IsConnected == true);
        if (_polling.Running)
        {
            _timer.Start();
        }
        else
        {
            _timer.Stop();
        }
        if (start)
        {
            _ = LoadAsync();
        }
    }

    private void OnTick()
    {
        if (_vault?.IsConnected != true)
        {
            // Signed out behind the page's back.
            Watch();
            return;
        }
        _ = LoadAsync();
    }

    /// <summary>Everything, as after changing something.</summary>
    public Task LoadAsync()
    {
        _polling.AskEverythingNext();
        return LoadAsync(byHand: true);
    }

    private async Task LoadAsync(bool byHand)
    {
        if (_vault is not { IsConnected: true } vault)
        {
            return;
        }
        if (_loading)
        {
            // What is under way may be from before the change that this is about.
            _again |= byHand;
            return;
        }
        _loading = true;
        try
        {
            do
            {
                _again = false;
                await AskAsync(vault, byHand);
            }
            while (_again && vault.IsConnected);
        }
        finally
        {
            _loading = false;
        }
    }

    private async Task AskAsync(DriveVaultService vault, bool byHand)
    {
        var account = _account;
        var everything = _polling.NextIsEverything();
        var health = vault.GetServerHealthAsync();
        var people = everything ? vault.ListPeopleAsync() : null;
        var stats = everything ? vault.GetServerStatsAsync() : null;
        var mail = everything ? vault.GetMailSettingsAsync() : null;

        Exception? failed = null;
        ServerHealth? told = null;
        try
        {
            told = await health;
        }
        catch (Exception ex)
        {
            failed = ex;
        }
        Exception? restFailed = null;
        if (everything)
        {
            try
            {
                await Task.WhenAll(people!, stats!, mail!);
            }
            catch (Exception ex)
            {
                restFailed = ex;
            }
        }
        if (account != _account)
        {
            // Signed out, or in to another account, while the server was asked.
            return;
        }

        if (failed is null)
        {
            (_health, _healthAsked) = (told, true);
            _polling.Answered(DateTimeOffset.Now);
        }
        else
        {
            _polling.Failed(failed);
            if (_polling.Stopped)
            {
                _timer.Stop();
            }
        }
        if (everything && restFailed is null)
        {
            (_stats, _mail) = (await stats!, await mail!);
            ShowPeople(await people!);
            _toldOfFailure = false;
        }
        else if (restFailed is not null && failed is null && (byHand || !_toldOfFailure))
        {
            // When the server cannot be reached at all, the top of the page says so already.
            _toldOfFailure = true;
            Tell(InfoBarSeverity.Error, "Could not load the people", ErrorText.FormatError(restFailed));
            _polling.AskEverythingNext();
        }
        Render();
    }

    // ---------------------------------------------------------------------------------------------
    // Showing it
    // ---------------------------------------------------------------------------------------------

    private void Render()
    {
        var now = DateTimeOffset.Now;
        var verdict = _polling.Problem is { } problem ? ServerConsole.Verdict(problem, _polling.LastAnswer, now)
            : _health is not null ? ServerConsole.Verdict(_health)
            : _stats is not null ? ServerConsole.Verdict(_stats, now)
            : new ConsoleVerdict(null, "Asking the server", string.Empty);
        VerdictIcon.Show(verdict.State, verdict.Reached);
        Set(VerdictTitle, verdict.Title);
        Set(VerdictDetail, verdict.Detail);
        VerdictDetail.Visibility = VisibleIf(verdict.Detail.Length > 0);
        Set(CheckedText, verdict.Reached && _polling.LastAnswer is { } answered
            ? $"Checked {ServerConsole.Ago(answered, now)}. This page keeps itself up to date."
            : string.Empty);
        CheckedText.Visibility = VisibleIf(CheckedText.Text.Length > 0);

        OlderBar.IsOpen = _healthAsked && _health is null;
        ShowProblems(now);
        ShowTiles(now);
        ShowSections(now);
        DrawChart();
        ShowEvents(now);
        ShowMail();
    }

    private void ShowProblems(DateTimeOffset now)
    {
        var problems = _health?.Problems ?? [];
        ProblemsPanel.Visibility = VisibleIf(problems.Length > 0);
        for (var at = 0; at < problems.Length; at++)
        {
            if (at == _problems.Count)
            {
                var added = new InfoBar { Severity = InfoBarSeverity.Warning, IsClosable = false, IsOpen = true };
                _problems.Add(added);
                ProblemsPanel.Children.Add(added);
            }
            var (bar, problem) = (_problems[at], problems[at]);
            var message = string.Join(" ", new[] { problem.Detail, ServerConsole.Since(problem, now) is { Length: > 0 } since ? $"{since}." : null }
                .Where(part => !string.IsNullOrEmpty(part)));
            if (bar.Title != problem.Text || bar.Message != message)
            {
                (bar.Title, bar.Message) = (problem.Text, message);
            }
        }
        while (_problems.Count > problems.Length)
        {
            ProblemsPanel.Children.Remove(_problems[^1]);
            _problems.RemoveAt(_problems.Count - 1);
        }
    }

    private void ShowTiles(DateTimeOffset now)
    {
        Tiles.Visibility = VisibleIf(_stats is not null);
        if (_stats is not { } stats)
        {
            return;
        }
        Set(StoredText, PeopleFormat.Bytes(stats.UsedBytes));
        DiskBar.Visibility = VisibleIf(stats.DiskTotalBytes > 0);
        DiskBar.Maximum = Math.Max(1, stats.DiskTotalBytes);
        DiskBar.Value = stats.DiskTotalBytes - Math.Min(stats.DiskFreeBytes, stats.DiskTotalBytes);
        Set(DiskText, stats.DiskTotalBytes == 0
            ? $"{PeopleFormat.Bytes(stats.AdminUsedBytes)} of it is yours"
            : $"{PeopleFormat.Bytes(stats.DiskFreeBytes)} of {PeopleFormat.Bytes(stats.DiskTotalBytes)} free. {PeopleFormat.Bytes(stats.AdminUsedBytes)} is yours.");
        // The admin is somebody too.
        Set(PeopleText, $"{stats.People + 1}");
        Set(InvitedText, stats.Invited == 0 ? "with you" : $"with you, and {stats.Invited} invited");
        Set(PeopleTab.Text, $"People ({stats.People + stats.Invited})", text => PeopleTab.Text = text);
        Set(BackupText, !stats.BackupsOn ? "Off"
            : stats.LastBackupAt is { } at ? Sentence(PeopleFormat.Ago(DateTimeOffset.FromUnixTimeMilliseconds(at), now))
            : "None yet");
        Set(BackupDetailText, stats.BackupsOn ? "Once a day, to another place" : "Not set up. The guide of the server says how");

        var copies = _health?.Copies.Length ?? 0;
        if (copies > 1)
        {
            // No one machine to tell about.
            Set(ServerText, $"{copies} copies");
            Set(ServerDetailText, stats.ServerVersion is { } version ? $"They share the work. This one runs {version}." : "They share the work.");
            return;
        }
        Set(ServerText, stats.ServerVersion ?? "Running");
        var memory = stats.MemoryTotalBytes is { } total && stats.MemoryFreeBytes is { } free && total > 0
            ? $" Memory {100 - (100 * Math.Min(free, total) / total)}% used."
            : string.Empty;
        var load = stats.Load is { } busy ? $" Processor {Math.Min(100, 100 * busy / Math.Max(1, stats.Processors)):0}% busy." : string.Empty;
        Set(ServerDetailText, $"Up for {PeopleFormat.Uptime(stats.UptimeSeconds)}.{memory}{load}");
    }

    private void ShowSections(DateTimeOffset now)
    {
        var sections = _health is null ? [] : ServerConsole.Sections(_health, _mail, now);
        HealthPanel.Visibility = VisibleIf(sections.Count > 0);
        foreach (var gone in _sections.Keys.Except(sections.Select(section => section.Id)).ToList())
        {
            SectionsPanel.Children.Remove(_sections[gone]);
            _sections.Remove(gone);
        }
        for (var at = 0; at < sections.Count; at++)
        {
            if (!_sections.TryGetValue(sections[at].Id, out var view))
            {
                view = _sections[sections[at].Id] = new ConsoleSectionView();
                // Only email can be set up from here.
                view.SetUpClick += OnMailClick;
                SectionsPanel.Children.Insert(Math.Min(at, SectionsPanel.Children.Count), view);
            }
            else if (SectionsPanel.Children.IndexOf(view) is var was && was != at)
            {
                SectionsPanel.Children.Move((uint)was, (uint)at);
            }
            view.Show(sections[at]);
        }
    }

    private void DrawChart()
    {
        if (_drawing)
        {
            return;
        }
        _drawing = true;
        try
        {
            var traffic = _health?.Traffic;
            // Without the day there is nothing to choose between.
            PeriodChoice.Visibility = VisibleIf(traffic is not null && _stats is not null);
            var day = traffic is not null && (PeriodChoice.SelectedIndex == 0 || _stats is null);
            var measures = day ? ServerConsole.DayMeasures : ServerConsole.MonthMeasures;
            if (MeasureChoice.Tag != measures)
            {
                MeasureChoice.Tag = measures;
                MeasureChoice.Items.Clear();
                foreach (var each in measures)
                {
                    MeasureChoice.Items.Add(new ComboBoxItem { Content = ServerConsole.Name(each) });
                }
                MeasureChoice.SelectedIndex = 0;
            }
            var measure = measures[Math.Clamp(MeasureChoice.SelectedIndex, 0, measures.Length - 1)];
            var chart = day ? ServerConsole.Day(traffic!, measure, DateTimeOffset.Now)
                : _stats is not null ? ServerConsole.Month(_stats, measure, DateOnly.FromDateTime(DateTime.UtcNow))
                : null;
            ChartPanel.Visibility = VisibleIf(chart is not null);
            if (chart is null)
            {
                return;
            }

            if (_bars.Count != chart.Bars.Count)
            {
                _bars.Clear();
                Chart.Children.Clear();
                Chart.ColumnDefinitions.Clear();
                Chart.ColumnSpacing = chart.Bars.Count > 40 ? 2 : 3;
                for (var at = 0; at < chart.Bars.Count; at++)
                {
                    Chart.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
                    var bar = new Border();
                    Grid.SetColumn(bar, at);
                    Chart.Children.Add(bar);
                    _bars.Add(bar);
                }
            }
            var highest = Math.Max(1, chart.Bars.Max(bar => bar.Value));
            for (var at = 0; at < _bars.Count; at++)
            {
                var (bar, value) = (_bars[at], chart.Bars[at]);
                var height = Math.Max(2, Math.Round(Chart.Height * value.Value / highest));
                if (bar.Height != height)
                {
                    bar.Height = height;
                }
                var style = (Style)Resources[value.Value > 0 ? "BarStyle" : "EmptyBarStyle"];
                if (bar.Style != style)
                {
                    bar.Style = style;
                }
                if (ToolTipService.GetToolTip(bar) as string != value.Text)
                {
                    ToolTipService.SetToolTip(bar, value.Text);
                }
            }
            Set(ChartFromText, chart.From);
            Set(ChartToText, chart.To);
            Set(ChartSummaryText, chart.Summary);
            var spoken = $"{ServerConsole.Name(measure)}, {(day ? "the last 24 hours" : "the last 30 days")}. {chart.Summary}";
            if (AutomationProperties.GetName(Chart) != spoken)
            {
                AutomationProperties.SetName(Chart, spoken);
            }
        }
        finally
        {
            _drawing = false;
        }
    }

    private void ShowEvents(DateTimeOffset now)
    {
        EventsPanel.Visibility = VisibleIf(_health is not null);
        var all = (_health?.Events ?? []).Select(happened => ServerConsole.Event(happened, now)).ToList();
        var events = _allEvents ? all : all.Take(FewEvents).ToList();
        NoEventsText.Visibility = VisibleIf(all.Count == 0);
        MoreEventsButton.Visibility = VisibleIf(all.Count > FewEvents);
        MoreEventsButton.Content = _allEvents ? "Show fewer" : $"Show all {all.Count}";
        // Drawn again only when something happened, so that nothing moves under somebody's eyes.
        var shown = string.Join('\n', events);
        if (shown == _eventsShown)
        {
            return;
        }
        _eventsShown = shown;
        EventsList.Children.Clear();
        foreach (var happened in events)
        {
            var row = new Grid { ColumnSpacing = 14, Padding = new Thickness(0, 8, 0, 8) };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            var icon = new FontIcon
            {
                Glyph = happened.Glyph,
                Style = (Style)Resources[happened.Bad ? "BadEventIconStyle" : "EventIconStyle"],
                VerticalAlignment = VerticalAlignment.Top,
                Margin = new Thickness(0, 2, 0, 0),
            };
            AutomationProperties.SetAccessibilityView(icon, AccessibilityView.Raw);
            var text = new StackPanel { Spacing = 2 };
            var title = new TextBlock { Text = happened.Text, TextWrapping = TextWrapping.Wrap };
            // One line to hear, in place of three pieces.
            AutomationProperties.SetName(title, $"{happened.When}: {happened.Text}. {happened.Detail}");
            text.Children.Add(title);
            if (happened.Detail is { } detail)
            {
                var more = new TextBlock { Text = detail, Style = (Style)Application.Current.Resources["FaintTextStyle"] };
                AutomationProperties.SetAccessibilityView(more, AccessibilityView.Raw);
                text.Children.Add(more);
            }
            var when = new TextBlock { Text = happened.When, Style = (Style)Application.Current.Resources["FaintTextStyle"] };
            AutomationProperties.SetAccessibilityView(when, AccessibilityView.Raw);
            Grid.SetColumn(text, 1);
            Grid.SetColumn(when, 2);
            row.Children.Add(icon);
            row.Children.Add(text);
            row.Children.Add(when);
            EventsList.Children.Add(row);
        }
    }

    private void ShowMail()
    {
        var mail = _mail;
        Set(MailText, mail is null ? "Send invitations by email" : $"Sends as {mail.Sender}");
        Set(MailDetailText, mail is null ? "Not set up. You can always send the link yourself." : $"Through {mail.Host}, always encrypted");
        var action = mail is null ? "Set up" : "Change";
        if (MailButton.Content as string != action)
        {
            MailButton.Content = action;
            AutomationProperties.SetName(MailButton, mail is null ? "Set up email" : "Change email");
        }
        MailTestButton.Visibility = VisibleIf(mail is not null);
    }

    /// <summary>Each person keeps their line, so that a menu that is open on it stays where it is.</summary>
    private void ShowPeople(IReadOnlyList<PersonSummary> people)
    {
        var now = DateTimeOffset.Now;
        var ids = people.Select(person => person.PersonId).ToHashSet();
        for (var at = _people.Count - 1; at >= 0; at--)
        {
            if (!ids.Contains(_people[at].Person.PersonId))
            {
                _people.RemoveAt(at);
            }
        }
        for (var at = 0; at < people.Count; at++)
        {
            var status = PeopleFormat.Status(people[at], now);
            var was = -1;
            for (var each = at; each < _people.Count && was < 0; each++)
            {
                was = _people[each].Person.PersonId == people[at].PersonId ? each : -1;
            }
            if (was < 0)
            {
                _people.Insert(at, new PersonRow(people[at], status));
                continue;
            }
            if (was != at)
            {
                _people.Move(was, at);
            }
            _people[at].Update(people[at], status);
        }
        while (_people.Count > people.Count)
        {
            // The server named somebody twice.
            _people.RemoveAt(_people.Count - 1);
        }
        NobodyText.Visibility = VisibleIf(_people.Count == 0);
    }

    private void OnTabChanged(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        if (ServerPanel is null)
        {
            return;
        }
        var people = sender.SelectedItem == PeopleTab;
        ServerPanel.Visibility = VisibleIf(!people);
        PeoplePanel.Visibility = VisibleIf(people);
    }

    private void OnChartChoiceChanged(object sender, SelectionChangedEventArgs e)
    {
        if (Chart is not null)
        {
            DrawChart();
        }
    }

    private void OnMoreEventsClick(object sender, RoutedEventArgs e)
    {
        _allEvents = !_allEvents;
        ShowEvents(DateTimeOffset.Now);
    }

    private void OnTilesSizeChanged(object sender, SizeChangedEventArgs e)
    {
        var columns = e.NewSize.Width < 720 ? 2 : 4;
        if (Tiles.ColumnDefinitions.Count == columns)
        {
            return;
        }
        Tiles.ColumnDefinitions.Clear();
        Tiles.RowDefinitions.Clear();
        for (var i = 0; i < columns; i++)
        {
            Tiles.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        }
        FrameworkElement[] tiles = [StorageTile, PeopleTile, BackupTile, MachineTile];
        for (var i = 0; i < tiles.Length; i++)
        {
            if (i % columns == 0)
            {
                Tiles.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            }
            Grid.SetColumn(tiles[i], i % columns);
            Grid.SetRow(tiles[i], i / columns);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // What the admin does
    // ---------------------------------------------------------------------------------------------

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await LoadAsync();

    private async void OnInviteClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null)
        {
            return;
        }
        Invitation? invitation = null;
        var dialog = new PersonDialog();
        if (await dialog.AskAsync(XamlRoot, async () =>
            invitation = await _vault.InvitePersonAsync(dialog.PersonName, dialog.Email, dialog.Limit)) &&
            invitation is not null)
        {
            await ShowInvitationAsync(invitation, dialog.PersonName, dialog.Email);
        }
    }

    private async Task ShowInvitationAsync(Invitation invitation, string name, string? email)
    {
        var dialog = new InvitationDialog(invitation, name, email, _mail is not null, address =>
            _vault!.EmailInvitationAsync(invitation, address))
        {
            XamlRoot = XamlRoot,
        };
        await DialogForm.ShowAsync(dialog);
        PeopleTab.IsSelected = true;
        await LoadAsync();
    }

    private void OnPersonMenuClick(object sender, RoutedEventArgs e)
    {
        if (sender is not Button { DataContext: PersonRow row } button)
        {
            return;
        }
        var person = row.Person;
        var menu = new MenuFlyout();
        void Add(string text, string glyph, Func<Task> action)
        {
            var item = new MenuFlyoutItem { Text = text, Icon = new FontIcon { Glyph = glyph } };
            item.Click += async (_, _) => await action();
            menu.Items.Add(item);
        }
        Add("Change name or limit", "\uE70F", () => EditAsync(person));
        if (person.JoinedAt is null)
        {
            Add("New invitation", "\uE724", () => InviteAgainAsync(person));
        }
        else if (person.Paused)
        {
            Add("Let them in again", "\uE768", () => SetPausedAsync(person, false));
        }
        else
        {
            Add("Pause", "\uE769", () => SetPausedAsync(person, true));
        }
        menu.Items.Add(new MenuFlyoutSeparator());
        Add("Remove", "\uE74D", () => RemoveAsync(person));
        menu.ShowAt(button);
    }

    private async Task EditAsync(PersonSummary person)
    {
        var dialog = new PersonDialog(person);
        if (await dialog.AskAsync(XamlRoot, () => _vault!.ChangePersonAsync(
            person.PersonId, dialog.PersonName, dialog.Email, dialog.Limit, person.Paused)))
        {
            await LoadAsync();
        }
    }

    private Task InviteAgainAsync(PersonSummary person) => TryAsync("Could not make an invitation", async () =>
        await ShowInvitationAsync(
            await _vault!.InviteAgainAsync(person.PersonId), person.Name ?? "them", person.Email));

    private Task SetPausedAsync(PersonSummary person, bool paused) => TryAsync("Could not change this", async () =>
    {
        // Without the name there would be nothing to seal again.
        await _vault!.ChangePersonAsync(
            person.PersonId, person.Name ?? "Unnamed", person.Email, person.LimitBytes, paused);
        await LoadAsync();
        Tell(InfoBarSeverity.Success, paused ? "Paused" : "Not paused any more", paused
            ? $"{person.Name} cannot reach their drive until you let them in again. Nothing was deleted."
            : $"{person.Name} can use their drive again.");
    });

    private async Task RemoveAsync(PersonSummary person)
    {
        var dialog = new RemovePersonDialog(person);
        if (await dialog.AskAsync(XamlRoot, () =>
            _vault!.RemovePersonAsync(_serverUrl!(), dialog.Password, person.PersonId)))
        {
            await LoadAsync();
            Tell(InfoBarSeverity.Success, "Removed", $"{person.Name} and everything they stored are gone from the server.");
        }
    }

    private async void OnMailClick(object sender, RoutedEventArgs e)
    {
        var dialog = new MailSettingsDialog(_mail, _stats?.Warns == true);
        var saved = await dialog.AskAsync(XamlRoot, () => _vault!.SaveMailSettingsAsync(dialog.Settings, dialog.Password));
        if (dialog.TurnedOff)
        {
            await TryAsync("Could not turn email off", () => _vault!.ForgetMailSettingsAsync());
        }
        if (saved || dialog.TurnedOff)
        {
            await LoadAsync();
        }
    }

    private async void OnMailTestClick(object sender, RoutedEventArgs e)
    {
        var dialog = new TestMailDialog();
        if (await dialog.AskAsync(XamlRoot, () => _vault!.SendTestMailAsync(dialog.Email)))
        {
            Tell(InfoBarSeverity.Success, "Sent", $"Look for it in the inbox of {dialog.Email}, or in the spam folder.");
        }
    }

    private async Task TryAsync(string problem, Func<Task> action)
    {
        try
        {
            await action();
        }
        catch (Exception ex)
        {
            Tell(InfoBarSeverity.Error, problem, ErrorText.FormatError(ex));
        }
    }

    private void Tell(InfoBarSeverity severity, string title, string message)
    {
        PageStatus.Severity = severity;
        PageStatus.Title = title;
        PageStatus.Message = message;
        PageStatus.IsOpen = true;
    }

    private static Visibility VisibleIf(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

    private static string Sentence(string text) => text.Length == 0 ? text : char.ToUpperInvariant(text[0]) + text[1..];

    /// <summary>Text that is set again is read out again, and drawn again.</summary>
    private static void Set(TextBlock block, string text)
    {
        if (block.Text != text)
        {
            block.Text = text;
        }
    }

    private static void Set(string was, string text, Action<string> set)
    {
        if (was != text)
        {
            set(text);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // For the pictures of the app
    // ---------------------------------------------------------------------------------------------

    /// <summary>
    /// A made-up server: `people` or `console` for one that is well, `console-problems`,
    /// `console-copies`, `console-old` and `console-offline`. With `-open`, what is behind the checks
    /// shows too. `console-live` is a server whose day changes every two seconds, to see that the page
    /// follows without jumping. Nothing is asked of any server.
    /// </summary>
    public void ShowSample(string name = "people", double scroll = 0)
    {
        _sample = true;
        _timer.Stop();
        var now = DateTimeOffset.Now;
        var open = name.EndsWith("-open", StringComparison.Ordinal);
        var kind = open ? name[..^"-open".Length] : name;
        ShowSampleData(kind == "console-live" ? "console" : kind);
        if (kind == "console-live")
        {
            string[] days = ["console-problems", "console-copies", "console-offline", "console"];
            var turn = 0;
            var live = new DispatcherTimer { Interval = TimeSpan.FromSeconds(2) };
            live.Tick += (_, _) => ShowSampleData(days[turn++ % days.Length]);
            live.Start();
        }
        (name.StartsWith("console", StringComparison.Ordinal) ? ServerTab : PeopleTab).IsSelected = true;
        foreach (var section in _sections.Values)
        {
            section.IsOpen = open;
        }
        if (scroll > 0)
        {
            // Once the page knows how long it is.
            DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
            {
                Scroller.UpdateLayout();
                Scroller.ChangeView(null, Scroller.ScrollableHeight * scroll, null, disableAnimation: true);
            });
        }
    }

    private void ShowSampleData(string kind)
    {
        var now = DateTimeOffset.Now;
        var sample = ServerConsoleSamples.Named(kind, now);
        (_health, _healthAsked, _stats, _mail) = (sample.Health, true, sample.Stats, sample.Mail);
        ShowPeople(sample.People);
        _polling.Answered(now - (sample.SilentFor ?? TimeSpan.Zero));
        if (sample.SilentFor is not null)
        {
            _polling.Failed(new DriveException.Network("sample"));
        }
        Render();
    }
}
