using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>Turns photo search on and off, and shows how it is doing.</summary>
public sealed partial class PhotoSearchCard : UserControl
{
    private PhotoSearchService? _search;
    private AppSettings? _settings;
    private bool _showing;

    public PhotoSearchCard()
    {
        InitializeComponent();
    }

    public void Initialize(PhotoSearchService search, AppSettings settings)
    {
        (_search, _settings) = (search, settings);
        search.StatusChanged += status => DispatcherQueue.TryEnqueue(() => Show(status));
        ShowSwitch(settings.PhotoSearch);
    }

    /// <summary>Made-up numbers for the pictures of the app.</summary>
    public void ShowSample()
    {
        ShowSwitch(true);
        Show(new PhotoSearchStatus("Looking at your photos on this PC: 3,120 of 8,400", 37));
    }

    private void ShowSwitch(bool on)
    {
        _showing = true;
        Switch.IsOn = on;
        _showing = false;
        if (!on)
        {
            StatusText.Visibility = WorkBar.Visibility = Visibility.Collapsed;
        }
    }

    private void Show(PhotoSearchStatus status)
    {
        StatusText.Text = status.Text;
        StatusText.Visibility = Switch.IsOn ? Visibility.Visible : Visibility.Collapsed;
        WorkBar.Value = status.Percent ?? 0;
        WorkBar.Visibility = Switch.IsOn && status.Percent is not null ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnToggled(object sender, RoutedEventArgs e)
    {
        if (_showing || _search is null || _settings is null)
        {
            return;
        }
        _settings.PhotoSearch = Switch.IsOn;
        AppSettingsService.Save(_settings);
        AppEventLog.Current.LogSettingChanged(SettingKey.PhotoSearch);
        if (Switch.IsOn)
        {
            _search.Start();
        }
        else
        {
            _search.TurnOff();
            ShowSwitch(false);
        }
    }

    private async void OnEraseClick(object sender, RoutedEventArgs e)
    {
        if (_search is null || _settings is null)
        {
            return;
        }
        var confirm = new ContentDialog
        {
            Title = "Erase photo search?",
            Content = new TextBlock
            {
                Text = "What was found out about your photos is erased from your server and all your devices. " +
                    "Your photos stay as they are. If you turn photo search on again, it starts over.",
                TextWrapping = TextWrapping.Wrap,
            },
            PrimaryButtonText = "Erase",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = XamlRoot,
        };
        if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
        {
            return;
        }
        EraseButton.IsEnabled = false;
        try
        {
            _settings.PhotoSearch = false;
            AppSettingsService.Save(_settings);
            await _search.EraseAsync();
            ShowSwitch(false);
        }
        catch (Exception ex)
        {
            AppEventLog.Current.LogActionFailed(AppAction.Settings, ex);
            ShowSwitch(false);
            StatusText.Text = "Not everything could be erased. " + ErrorText.FormatError(ex);
            StatusText.Visibility = Visibility.Visible;
        }
        finally
        {
            EraseButton.IsEnabled = true;
        }
    }
}
