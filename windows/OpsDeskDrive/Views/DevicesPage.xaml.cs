using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed record DeviceRowViewModel(
    string DeviceId,
    string? Name,
    string? Platform,
    long CreatedAt,
    long? LastUsedAt,
    bool IsCurrent)
{
    public string Title => Name ?? "Unnamed device";

    public string Details =>
        (Platform is null ? "" : $"{Platform} · ") +
        $"Signed in {Format(CreatedAt)} · " +
        (LastUsedAt is null ? "Last use not recorded" : $"Last used {Format(LastUsedAt.Value)}");

    public Visibility ThisDeviceVisibility => IsCurrent ? Visibility.Visible : Visibility.Collapsed;

    // This device signs out from Settings, which also stops the File Explorer folder.
    public Visibility SignOutVisibility => IsCurrent ? Visibility.Collapsed : Visibility.Visible;

    private static string Format(long unixSeconds) => PresentationFormat.FormatUnixDate(unixSeconds);
}

public sealed partial class DevicesPage : UserControl
{
    private readonly ObservableCollection<DeviceRowViewModel> _devices = new();
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loading;

    public DevicesPage()
    {
        InitializeComponent();
        DevicesListView.ItemsSource = _devices;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public void Clear() => _devices.Clear();

    /// <summary>Tell the list what this device is called. Never gets in the way of signing in.</summary>
    public async Task RegisterThisDeviceAsync()
    {
        if (_vault is null)
        {
            return;
        }

        try
        {
            await _vault.RegisterDeviceAsync();
        }
        catch
        {
            // The device is listed without a name until a later attempt succeeds.
        }
    }

    public async Task LoadAsync()
    {
        if (_vault is null || _loading)
        {
            return;
        }

        _loading = true;
        RefreshButton.IsEnabled = false;
        PageStatus.IsOpen = false;
        _devices.Clear();
        try
        {
            await RegisterThisDeviceAsync();
            foreach (var device in await _vault.ListDevicesAsync())
            {
                _devices.Add(new DeviceRowViewModel(
                    device.DeviceId,
                    device.Name,
                    device.Platform,
                    device.CreatedAt,
                    device.LastUsedAt,
                    device.IsCurrent));
            }
        }
        catch (Exception ex)
        {
            ShowError("Could not load your devices", ex);
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
        }
    }

    private async void OnAddClick(object sender, RoutedEventArgs e)
    {
        if (_vault is null)
        {
            return;
        }
        var added = await new DeviceLinkDialog().AddAsync(XamlRoot, _vault.OfferToSignIn());
        if (added is false)
        {
            return;
        }
        await LoadAsync();
        PageStatus.Severity = added is true ? InfoBarSeverity.Success : InfoBarSeverity.Warning;
        PageStatus.Title = added is true ? "The new device is signed in" : "The device may be signed in already";
        PageStatus.Message = added is true
            ? "It says its name here as soon as it has opened your drive."
            : "If you do not want it, sign it out here.";
        PageStatus.IsOpen = true;
    }

    private async void OnSignOutDeviceClick(object sender, RoutedEventArgs e)
    {
        if (sender is not Button button ||
            button.DataContext is not DeviceRowViewModel device ||
            _vault is null)
        {
            return;
        }

        button.IsEnabled = false;
        try
        {
            var confirm = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = $"Sign out {device.Title}?",
                Content = "It will need your email and password to connect again. Files already downloaded to it stay there.",
                PrimaryButtonText = "Sign out",
                CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Close,
            };
            if (await DialogForm.ShowAsync(confirm) != ContentDialogResult.Primary)
            {
                return;
            }

            await _vault.SignOutDeviceAsync(device.DeviceId);
            _devices.Remove(device);
            PageStatus.Severity = InfoBarSeverity.Success;
            PageStatus.Title = "Device signed out";
            PageStatus.Message = $"{device.Title} can no longer reach your drive.";
            PageStatus.IsOpen = true;
        }
        catch (Exception ex)
        {
            ShowError("Could not sign out the device", ex);
        }
        finally
        {
            button.IsEnabled = true;
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await LoadAsync();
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
        PageStatus.Message = ErrorText.FormatError(ex);
        PageStatus.IsOpen = true;
    }
}
