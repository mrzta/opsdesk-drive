using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

/// <summary>Who is in a shared folder. Its owner lets people in here and takes them out.</summary>
public sealed partial class FolderPeopleDialog : ContentDialog
{
    private readonly ISharedFolderPeople _people;
    private readonly bool _mine;
    private bool _busy;

    internal FolderPeopleDialog(ISharedFolderPeople people, string folderName, bool mine)
    {
        InitializeComponent();
        _people = people;
        _mine = mine;
        Title = mine ? $"Share {folderName}" : $"People in {folderName}";
        InvitePanel.Visibility = RemovedText.Visibility = mine ? Visibility.Visible : Visibility.Collapsed;

        AccessibilityService.Configure(this);
        Loaded += async (_, _) => await TryAsync(() => Task.CompletedTask);
    }

    private async void OnInviteClick(object sender, RoutedEventArgs e)
    {
        var role = RoleBox.SelectedIndex == 0 ? FolderRole.Editor : FolderRole.Viewer;
        await TryAsync(async () =>
        {
            var invitation = await _people.InviteAsync(role);
            LinkBox.Text = invitation.Link;
            QrHolder.Content = QrCodeView.For(invitation.Link, 160, "QR code of the invitation link");
            LinkPanel.Visibility = Visibility.Visible;
        });
    }

    private void OnCopyClick(object sender, RoutedEventArgs e)
    {
        var package = new DataPackage();
        package.SetText(LinkBox.Text);
        // Not into the clipboard history or to other PCs: whoever has it can join.
        Clipboard.SetContentWithOptions(package, new ClipboardContentOptions { IsAllowedInHistory = false, IsRoamable = false });
        Tell(InfoBarSeverity.Success, "Copied.");
    }

    /// <summary>Does it, and shows afterwards how it is now.</summary>
    private async Task TryAsync(Func<Task> action)
    {
        if (_busy)
        {
            return;
        }
        _busy = true;
        InviteButton.IsEnabled = MembersPanel.IsHitTestVisible = InvitesPanel.IsHitTestVisible = false;
        BusyBar.Visibility = Visibility.Visible;
        StatusBar.IsOpen = false;
        try
        {
            await action();
        }
        catch (Exception ex)
        {
            Tell(InfoBarSeverity.Error, ErrorText.FormatError(ex));
        }
        try
        {
            await ShowAsync();
        }
        catch (Exception ex)
        {
            Tell(InfoBarSeverity.Error, ErrorText.FormatError(ex));
        }
        _busy = false;
        InviteButton.IsEnabled = MembersPanel.IsHitTestVisible = InvitesPanel.IsHitTestVisible = true;
        BusyBar.Visibility = Visibility.Collapsed;
    }

    private new async Task ShowAsync()
    {
        var problem = _mine ? await _people.ProblemAsync() : null;
        ProblemBar.Message = problem ?? string.Empty;
        ProblemBar.IsOpen = problem is not null;
        var members = await _people.MembersAsync();
        var invites = _mine ? await _people.InvitesAsync() : [];
        MembersPanel.Children.Clear();
        foreach (var member in members)
        {
            MembersPanel.Children.Add(Row(SharedFolders.NameOf(member), Actions(member, invites.Count > 0), member.Problem));
        }
        InvitesPanel.Children.Clear();
        foreach (var invite in invites)
        {
            var takeBack = new Button { Content = "Take back" };
            takeBack.Click += async (_, _) => await TryAsync(() => _people.TakeBackAsync(invite.InviteId));
            InvitesPanel.Children.Add(Row(SharedFolders.DescribeInvite(invite), takeBack));
        }
        OpenInvites.Visibility = invites.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private FrameworkElement Actions(FolderMember member, bool hasInvites)
    {
        if (member.MemberId.Length == 0)
        {
            return new TextBlock();
        }
        if (!_mine || member.IsMe)
        {
            return new TextBlock { Text = SharedFolders.RoleName(member.Role), VerticalAlignment = VerticalAlignment.Center };
        }
        var name = SharedFolders.NameOf(member);
        var role = new ComboBox { ItemsSource = new[] { "Can change", "Can look" }, SelectedIndex = member.Role == FolderRole.Editor ? 0 : 1, Width = 130 };
        AutomationProperties.SetName(role, $"What {name} can do");
        role.SelectionChanged += async (_, _) => await TryAsync(() =>
            _people.ChangeAsync(member.MemberId, role.SelectedIndex == 0 ? FolderRole.Editor : FolderRole.Viewer));

        // A second window over this one is not possible, so it asks right at the button.
        var sure = new Button { Content = $"Remove {name}" };
        // One of the links may be theirs.
        var endInvites = new CheckBox
        {
            Content = "Also end the links not used yet",
            IsChecked = hasInvites,
            Visibility = hasInvites ? Visibility.Visible : Visibility.Collapsed,
        };
        var ask = new Flyout { Content = new StackPanel { Spacing = 8, Children = { endInvites, sure } } };
        sure.Click += async (_, _) =>
        {
            ask.Hide();
            await TryAsync(() => _people.RemoveAsync(member.MemberId, endInvites.IsChecked == true));
        };
        var remove = new Button { Content = new FontIcon { Glyph = "\uE74D", FontSize = 14 }, Flyout = ask };
        AutomationProperties.SetName(remove, $"Remove {name}");
        ToolTipService.SetToolTip(remove, $"Remove {name}");
        return new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6, Children = { role, remove } };
    }

    private static Grid Row(string text, FrameworkElement actions, string? problem = null)
    {
        var row = new Grid { ColumnSpacing = 10, MinHeight = 36 };
        row.ColumnDefinitions.Add(new ColumnDefinition());
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        var words = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
        words.Children.Add(new TextBlock { Text = text, TextTrimming = TextTrimming.CharacterEllipsis });
        if (problem is not null)
        {
            words.Children.Add(new TextBlock { Text = problem, Style = (Style)Application.Current.Resources["FaintTextStyle"], TextWrapping = TextWrapping.Wrap });
        }
        row.Children.Add(words);
        Grid.SetColumn(actions, 1);
        row.Children.Add(actions);
        return row;
    }

    private void Tell(InfoBarSeverity severity, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Message = message;
        StatusBar.IsOpen = true;
    }
}
