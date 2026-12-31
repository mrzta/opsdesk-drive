using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Views;

/// <summary>How the server or a part of it is doing, as a sign in the colours of the theme.</summary>
public sealed partial class StateIcon : UserControl
{
    public StateIcon()
    {
        InitializeComponent();
    }

    public double IconSize
    {
        get => GoodIcon.FontSize;
        set
        {
            foreach (var icon in Icons)
            {
                icon.FontSize = value;
            }
        }
    }

    private FontIcon[] Icons => [GoodIcon, AttentionIcon, TroubleIcon, OffIcon, UnreachedIcon, UnknownIcon];

    /// <summary>Without a state there is nothing to judge by; not reached means that the server did not answer.</summary>
    internal void Show(HealthState? state, bool reached = true)
    {
        var shown = !reached ? UnreachedIcon : state switch
        {
            HealthState.Good => GoodIcon,
            HealthState.Attention => AttentionIcon,
            HealthState.Trouble => TroubleIcon,
            HealthState.Off => OffIcon,
            _ => UnknownIcon,
        };
        foreach (var icon in Icons)
        {
            icon.Visibility = icon == shown ? Visibility.Visible : Visibility.Collapsed;
        }
    }

    /// <summary>The same in a word, for somebody who hears the page.</summary>
    internal static string Word(HealthState? state) => state switch
    {
        HealthState.Good => "Good",
        HealthState.Attention => "Needs a look",
        HealthState.Trouble => "Not working",
        HealthState.Off => "Not set up",
        _ => "Not known",
    };
}
