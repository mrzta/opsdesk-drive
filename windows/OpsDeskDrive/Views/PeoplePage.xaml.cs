using System.Globalization;
using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed class PersonRow
{
    internal PersonRow(PersonSummary person, string status) => (Person, Status) = (person, status);

    internal PersonSummary Person { get; }
    public string Status { get; }
    public string Name => Person.Name ?? "Name cannot be read";
    public string Details => PeopleFormat.Details(Person);
    public string MenuName => $"What to do with {Name}";
}

/// <summary>For the admin: who is on the server, how it is doing, and how it sends email.</summary>
public sealed partial class PeoplePage : UserControl
{
    private readonly ObservableCollection<PersonRow> _people = [];
    private DriveVaultService? _vault;
    private Func<string>? _serverUrl;
    private ServerStats? _stats;
    private MailSettings? _mail;
    private bool _loading;

    public PeoplePage()
    {
        InitializeComponent();
        PeopleListView.ItemsSource = _people;
    }

    public void Initialize(DriveVaultService vault, Func<string> serverUrl)
    {
        _vault = vault;
        _serverUrl = serverUrl;
    }

    /// <summary>Nothing of one server may be seen after signing in to another.</summary>
    public void Clear()
    {
        _people.Clear();
        _stats = null;
        _mail = null;
        PageStatus.IsOpen = false;
        WarningBar.IsOpen = false;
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
            var people = _vault.ListPeopleAsync();
            var stats = _vault.GetServerStatsAsync();
            var mail = _vault.GetMailSettingsAsync();
            await Task.WhenAll(people, stats, mail);
            Show(await people, await stats, await mail);
        }
        catch (Exception ex)
        {
            Tell(InfoBarSeverity.Error, "Could not load this page", ErrorText.FormatError(ex));
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
        }
    }

    private void Show(IReadOnlyList<PersonSummary> people, ServerStats stats, MailSettings? mail)
    {
        var now = DateTimeOffset.Now;
        _stats = stats;
        _mail = mail;
        _people.Clear();
        foreach (var person in people)
        {
            _people.Add(new PersonRow(person, PeopleFormat.Status(person, now)));
        }
        NobodyText.Visibility = _people.Count == 0 ? Visibility.Visible : Visibility.Collapsed;

        StoredText.Text = PeopleFormat.Bytes(stats.UsedBytes);
        DiskBar.Maximum = Math.Max(1, stats.DiskTotalBytes);
        DiskBar.Value = stats.DiskTotalBytes - Math.Min(stats.DiskFreeBytes, stats.DiskTotalBytes);
        DiskText.Text = stats.DiskTotalBytes == 0
            ? $"{PeopleFormat.Bytes(stats.AdminUsedBytes)} of it is yours"
            : $"{PeopleFormat.Bytes(stats.DiskFreeBytes)} of {PeopleFormat.Bytes(stats.DiskTotalBytes)} free. {PeopleFormat.Bytes(stats.AdminUsedBytes)} is yours.";
        // The admin is somebody too.
        PeopleText.Text = $"{stats.People + 1}";
        InvitedText.Text = stats.Invited == 0 ? "with you" : $"with you, and {stats.Invited} invited";
        BackupText.Text = !stats.BackupsOn ? "Off"
            : stats.LastBackupAt is { } at ? PeopleFormat.Ago(DateTimeOffset.FromUnixTimeMilliseconds(at), now)
            : "None yet";
        BackupDetailText.Text = stats.BackupsOn ? "Once a day, to another disk" : "Run the setup line with --backup-to";
        ServerText.Text = stats.ServerVersion ?? "Running";
        var memory = stats.MemoryTotalBytes is { } total && stats.MemoryFreeBytes is { } free && total > 0
            ? $" Memory {100 - (100 * Math.Min(free, total) / total)}% used."
            : string.Empty;
        var load = stats.Load is { } busy ? $" Processor {Math.Min(100, 100 * busy / Math.Max(1, stats.Processors)):0}% busy." : string.Empty;
        ServerDetailText.Text = $"Up for {PeopleFormat.Uptime(stats.UptimeSeconds)}.{memory}{load}";
        var warning = PeopleFormat.Warning(stats, now);
        WarningBar.Message = warning ?? string.Empty;
        WarningBar.IsOpen = warning is not null;

        MailText.Text = mail is null ? "Send invitations by email" : $"Sends as {mail.Sender}";
        MailDetailText.Text = mail is null ? "Not set up. You can always send the link yourself." : $"Through {mail.Host}, always encrypted";
        MailButton.Content = mail is null ? "Set up" : "Change";
        AutomationProperties.SetName(MailButton, mail is null ? "Set up email" : "Change email");
        MailTestButton.Visibility = mail is null ? Visibility.Collapsed : Visibility.Visible;
        DrawChart();
    }

    private void DrawChart()
    {
        if (_stats is null || Chart is null)
        {
            return;
        }
        Chart.Children.Clear();
        Chart.ColumnDefinitions.Clear();
        var choice = ChartChoice.SelectedIndex;
        long Value(ServerDay day) => choice switch
        {
            1 => day.UploadedBytes,
            2 => day.DownloadedBytes,
            3 => day.FailedSignIns,
            _ => day.UsedBytes ?? 0,
        };
        string Text(long value) => choice == 3 ? $"{value}" : PeopleFormat.Bytes(value);
        // Days when the server was off have a place too.
        var known = _stats.Days.ToDictionary(day => day.Day);
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        var days = Enumerable.Range(0, 30).Select(back => today.AddDays(back - 29)).ToList();
        var highest = Math.Max(1, _stats.Days.Select(Value).DefaultIfEmpty(0).Max());
        for (var at = 0; at < days.Count; at++)
        {
            Chart.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            var value = known.TryGetValue(days[at].ToString("yyyy-MM-dd", CultureInfo.InvariantCulture), out var day) ? Value(day) : 0;
            var bar = new Border
            {
                Height = Math.Max(2, Chart.Height * value / highest),
                VerticalAlignment = VerticalAlignment.Bottom,
                CornerRadius = new CornerRadius(2, 2, 0, 0),
                Background = (Brush)Application.Current.Resources[
                    value > 0 ? "AccentFillColorDefaultBrush" : "ControlStrongFillColorDisabledBrush"],
            };
            ToolTipService.SetToolTip(bar, $"{days[at]:d MMMM}: {Text(value)}");
            Grid.SetColumn(bar, at);
            Chart.Children.Add(bar);
        }
        ChartFromText.Text = $"{days[0]:d MMM}";
        ChartToText.Text = $"Today: {Text(known.TryGetValue(days[^1].ToString("yyyy-MM-dd", CultureInfo.InvariantCulture), out var last) ? Value(last) : 0)}";
        AutomationProperties.SetName(Chart, $"{(ChartChoice.SelectedItem as ComboBoxItem)?.Content}, highest {Text(highest)}. {ChartToText.Text}");
    }

    private void OnChartChoiceChanged(object sender, SelectionChangedEventArgs e) => DrawChart();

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

    /// <summary>Made-up people for the pictures of the app.</summary>
    public void ShowSample()
    {
        var now = DateTimeOffset.Now;
        long At(double daysAgo) => now.AddDays(-daysAgo).ToUnixTimeMilliseconds();
        const ulong gb = 1UL << 30;
        PersonSummary Person(string name, string? email, ulong? limit, ulong used, ulong files, double active, bool paused = false) =>
            new($"{name}", name, email, limit, used, files, 2, At(active), At(90), At(80), null, paused);
        var days = Enumerable.Range(0, 30).Select(i => new ServerDay(
            DateOnly.FromDateTime(DateTime.UtcNow).AddDays(i - 29).ToString("yyyy-MM-dd", CultureInfo.InvariantCulture),
            900 + (i * 13 % 170), (long)((i * 7 % 11) + 1) << 28, (long)((i * 5 % 13) + 2) << 28, i % 9 == 4 ? 3 : 0,
            (long)(180 + (i * 3)) << 30)).ToArray();
        Show(
            [
                Person("Anna", "anna@example.com", 200 * gb, 48 * gb, 9210, 0.02),
                Person("Grandpa Joe", null, null, 12 * gb, 3104, 1.2),
                Person("Ben", "ben@example.com", 100 * gb, 91 * gb, 15022, 6, paused: true),
                new("4", "Mia", "mia@example.com", 50 * gb, 0, 0, 0, null, At(1), null, At(-6), false),
            ],
            new ServerStats("v1.1.3", 1_900_000, 3, 1, 116 * gb, 267 * gb, 90_000_000, 1500 * gb, 2000 * gb,
                1_200_000_000, 2_000_000_000, 0.12, 1, true, At(0.2), true, true, days),
            new MailSettings("smtp.example.com", 465, "tls", "drive", "Our drive <drive@example.com>", true, null));
    }
}
