using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>Lets the signed-in account choose how long old versions and the trash are kept.</summary>
public sealed partial class RetentionCard : UserControl
{
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loaded;
    private bool _busy;

    public RetentionCard()
    {
        InitializeComponent();
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public async Task RefreshAsync()
    {
        if (_vault is null || _busy)
        {
            return;
        }

        StatusBar.IsOpen = false;
        _loaded = false;
        SetBusy(true);
        try
        {
            var settings = await _vault.GetRetentionAsync();
            SelectDays(VersionsComboBox, settings.VersionsDays);
            SelectDays(TrashComboBox, settings.TrashDays);
            _loaded = true;
        }
        catch (Exception ex)
        {
            ShowError("Could not load retention settings", ex);
        }
        finally
        {
            SetBusy(false);
        }
    }

    private async void OnSaveClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null || _busy)
        {
            return;
        }

        StatusBar.IsOpen = false;
        SetBusy(true);
        try
        {
            var saved = await _vault.SetRetentionAsync(
                ParseDays(VersionsComboBox),
                ParseDays(TrashComboBox));
            AppEventLog.Current.LogSettingChanged(SettingKey.Retention);
            SelectDays(VersionsComboBox, saved.VersionsDays);
            SelectDays(TrashComboBox, saved.TrashDays);
            StatusBar.Severity = InfoBarSeverity.Success;
            StatusBar.Title = "Retention updated";
            StatusBar.Message =
                $"Old versions are kept {Describe(saved.VersionsDays)} and the trash {Describe(saved.TrashDays)}.";
            StatusBar.IsOpen = true;
        }
        catch (Exception ex)
        {
            ShowError("Could not save retention settings", ex);
        }
        finally
        {
            SetBusy(false);
        }
    }

    /// <summary>Made-up choices for the pictures of the app.</summary>
    public void ShowSample()
    {
        SelectDays(VersionsComboBox, 30);
        SelectDays(TrashComboBox, 30);
    }

    private static void SelectDays(ComboBox box, uint? days)
    {
        var tag = days?.ToString() ?? "always";
        foreach (var entry in box.Items)
        {
            if (entry is ComboBoxItem item && item.Tag is string value && value == tag)
            {
                box.SelectedItem = item;
                return;
            }
        }
        if (box.Items.Count > 0)
        {
            box.SelectedIndex = 0;
        }
    }

    private static uint? ParseDays(ComboBox box)
    {
        var tag = (box.SelectedItem as ComboBoxItem)?.Tag as string;
        if (tag == "always")
        {
            return null;
        }
        return uint.TryParse(tag, out var days) ? days : null;
    }

    private static string Describe(uint? days) =>
        days is null ? "always" : $"{days} days";

    private void SetBusy(bool busy)
    {
        _busy = busy;
        BusyRing.IsActive = busy;
        BusyRing.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
        VersionsComboBox.IsEnabled = !busy && _loaded;
        TrashComboBox.IsEnabled = !busy && _loaded;
        SaveButton.IsEnabled = !busy && _loaded;
    }

    private void ShowError(string title, Exception ex)
    {
        if (DriveVaultService.IsUnauthorized(ex))
        {
            _sessionEnded?.Invoke();
            return;
        }

        AppEventLog.LogActionErrorOrOffline(AppAction.Settings, OfflineOperation.VaultRequest, ex);
        StatusBar.Severity = InfoBarSeverity.Error;
        StatusBar.Title = title;
        StatusBar.Message = ErrorText.FormatError(ex);
        StatusBar.IsOpen = true;
    }
}
