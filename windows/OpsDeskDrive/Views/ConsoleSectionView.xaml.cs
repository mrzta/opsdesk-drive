using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>
/// One thing the server checks, as a line with its state. What more is known about it is behind the
/// line. Showing it again changes only the words that differ, so that an open line stays open and
/// nothing jumps while somebody reads.
/// </summary>
public sealed partial class ConsoleSectionView : UserControl
{
    private sealed record FactRow(TextBlock Label, TextBlock Value, ProgressBar? Bar);

    private sealed record GroupRows(StateIcon? Icon, TextBlock? Note, List<FactRow> Facts);

    private readonly List<GroupRows> _groups = [];
    private string? _shape;
    private bool _opens;

    public ConsoleSectionView()
    {
        InitializeComponent();
    }

    /// <summary>Somebody wants to set up what is not yet.</summary>
    public event RoutedEventHandler? SetUpClick;

    public bool IsOpen
    {
        get => _opens && More.IsExpanded;
        set => More.IsExpanded = value;
    }

    internal void Show(ConsoleSection section)
    {
        Icon.Show(section.State);
        Set(TitleText, section.Title);
        Set(DetailText, section.Detail);
        DetailText.Visibility = section.Detail.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
        var name = $"{section.Title}: {StateIcon.Word(section.State)}. {section.Detail}";
        if (AutomationProperties.GetName(More) != name)
        {
            AutomationProperties.SetName(More, name);
            AutomationProperties.SetName(Plain, name);
        }

        var canSetUp = section.CanSetUp ? Visibility.Visible : Visibility.Collapsed;
        if (SetUpButton.Visibility != canSetUp)
        {
            SetUpButton.Visibility = canSetUp;
            AutomationProperties.SetName(SetUpButton, $"Set up: {section.Title}");
        }

        var opens = section.Groups.Count > 0;
        if (opens != _opens)
        {
            // The same line, in the frame that fits.
            _opens = opens;
            Plain.Child = null;
            More.Header = null;
            if (opens)
            {
                More.Header = Header;
            }
            else
            {
                Plain.Child = Header;
            }
            More.Visibility = opens ? Visibility.Visible : Visibility.Collapsed;
            Plain.Visibility = opens ? Visibility.Collapsed : Visibility.Visible;
        }

        var shape = string.Join('\n', section.Groups.Select(group =>
            $"{group.Title}\t{group.State is null}\t{string.Join('\t', group.Facts.Select(fact => $"{fact.Label}{(fact.Fraction is null ? "" : "#")}"))}"));
        if (shape != _shape)
        {
            _shape = shape;
            Build(section.Groups);
        }
        for (var at = 0; at < section.Groups.Count; at++)
        {
            var (group, rows) = (section.Groups[at], _groups[at]);
            rows.Icon?.Show(group.State);
            if (rows.Note is { } note)
            {
                Set(note, group.Note ?? string.Empty);
                note.Visibility = string.IsNullOrEmpty(group.Note) ? Visibility.Collapsed : Visibility.Visible;
            }
            for (var each = 0; each < group.Facts.Count; each++)
            {
                var (fact, row) = (group.Facts[each], rows.Facts[each]);
                Set(row.Value, fact.Value);
                var style = (Style)Resources[fact.Warn ? "FactWarnStyle" : "FactValueStyle"];
                if (row.Value.Style != style)
                {
                    row.Value.Style = style;
                }
                var spoken = $"{fact.Label}: {fact.Value}";
                if (AutomationProperties.GetName(row.Label) != spoken)
                {
                    AutomationProperties.SetName(row.Label, spoken);
                }
                if (row.Bar is { } bar && fact.Fraction is { } fraction && Math.Abs(bar.Value - fraction) > 0.0005)
                {
                    bar.Value = fraction;
                }
            }
        }
    }

    private void OnSetUpClick(object sender, RoutedEventArgs e) => SetUpClick?.Invoke(this, e);

    private void Build(IReadOnlyList<ConsoleGroup> groups)
    {
        Groups.Children.Clear();
        _groups.Clear();
        foreach (var group in groups)
        {
            var panel = new StackPanel { Spacing = 10 };
            StateIcon? icon = null;
            TextBlock? note = null;
            if (group.Title is { } title)
            {
                var heading = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
                if (group.State is not null)
                {
                    icon = new StateIcon { IconSize = 16, VerticalAlignment = VerticalAlignment.Center };
                    AutomationProperties.SetAccessibilityView(icon, Microsoft.UI.Xaml.Automation.Peers.AccessibilityView.Raw);
                    heading.Children.Add(icon);
                }
                var name = new TextBlock
                {
                    Text = title,
                    Style = (Style)Application.Current.Resources["BodyStrongTextBlockStyle"],
                    TextWrapping = TextWrapping.Wrap,
                };
                AutomationProperties.SetHeadingLevel(name, Microsoft.UI.Xaml.Automation.Peers.AutomationHeadingLevel.Level3);
                AutomationProperties.SetName(name, group.State is { } state ? $"{title}: {StateIcon.Word(state)}" : title);
                heading.Children.Add(name);
                note = new TextBlock { Style = (Style)Application.Current.Resources["FaintTextStyle"], Margin = new Thickness(0, -6, 0, 0) };
                panel.Children.Add(heading);
                panel.Children.Add(note);
            }
            var facts = new List<FactRow>();
            foreach (var fact in group.Facts)
            {
                var row = new Grid { ColumnSpacing = 16, RowSpacing = 6 };
                row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star), MinWidth = 120 });
                row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
                row.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                row.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
                var label = new TextBlock { Text = fact.Label, Style = (Style)Resources["FactLabelStyle"] };
                var value = new TextBlock { MaxWidth = 420, Style = (Style)Resources["FactValueStyle"] };
                Grid.SetColumn(value, 1);
                row.Children.Add(label);
                row.Children.Add(value);
                ProgressBar? bar = null;
                if (fact.Fraction is not null)
                {
                    bar = new ProgressBar { Maximum = 1 };
                    AutomationProperties.SetAccessibilityView(bar, Microsoft.UI.Xaml.Automation.Peers.AccessibilityView.Raw);
                    Grid.SetRow(bar, 1);
                    Grid.SetColumnSpan(bar, 2);
                    row.Children.Add(bar);
                }
                panel.Children.Add(row);
                facts.Add(new(label, value, bar));
            }
            Groups.Children.Add(panel);
            _groups.Add(new(icon, note, facts));
        }
    }

    /// <summary>Text that is set again is read out again, and drawn again.</summary>
    private static void Set(TextBlock block, string text)
    {
        if (block.Text != text)
        {
            block.Text = text;
        }
    }
}
