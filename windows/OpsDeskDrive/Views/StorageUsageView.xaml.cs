using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed partial class StorageUsageView : UserControl
{
    private DriveVaultService? _vault;
    private bool _loading;

    public StorageUsageView()
    {
        InitializeComponent();
    }

    public DriveVaultService? Vault
    {
        get => _vault;
        set => _vault = value;
    }

    /// <summary>Whether the signed-in account manages the server.</summary>
    public event Action<bool>? AdminKnown;

    public async Task LoadAsync()
    {
        if (_vault is null || _loading)
        {
            return;
        }

        _loading = true;
        try
        {
            var usage = await _vault.GetUsageAsync();
            AdminKnown?.Invoke(usage.IsAdmin);
            var occupied = SaturatingAdd(usage.UsedBytes, usage.ReclaimableBytes);
            // The server's disk belongs to everybody on it, so without a limit there is nothing to fill up.
            UsageText.Text = usage.LimitBytes is { } limit
                ? $"{PresentationFormat.FormatBytes(occupied)} of {PresentationFormat.FormatBytes(limit)} used"
                : usage.FreeBytes > 0
                    ? $"{PresentationFormat.FormatBytes(usage.UsedBytes)} used, {PresentationFormat.FormatBytes(usage.FreeBytes)} free"
                    : $"{PresentationFormat.FormatBytes(usage.UsedBytes)} used";
            UsageBar.Visibility = usage.LimitBytes is > 0 ? Visibility.Visible : Visibility.Collapsed;
            UsageBar.Maximum = usage.LimitBytes ?? 1;
            UsageBar.Value = Math.Min(occupied, usage.LimitBytes ?? 0);
            BackupText.Text = PresentationFormat.ServerBackup(usage.BackupsOn, usage.LastBackup, DateTimeOffset.Now);
            BackupText.Visibility = BackupText.Text.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
            WarningText.Text = string.Join(" ", usage.Warnings);
            WarningText.Visibility = usage.Warnings.Count == 0 ? Visibility.Collapsed : Visibility.Visible;
        }
        catch (Exception ex)
        {
            UsageText.Text = $"Storage not known. {ErrorText.FormatError(ex)}";
            UsageBar.Visibility = Visibility.Collapsed;
        }
        finally
        {
            _loading = false;
        }
    }

    /// <summary>Made-up numbers for the pictures of the app.</summary>
    public void ShowSample()
    {
        UsageText.Text = "212 GB used, 1.4 TB free";
        var now = DateTimeOffset.Now;
        BackupText.Text = PresentationFormat.ServerBackup(true, now.AddHours(-5), now);
        BackupText.Visibility = Visibility.Visible;
    }

    private static ulong SaturatingAdd(ulong left, ulong right) =>
        left > ulong.MaxValue - right ? ulong.MaxValue : left + right;
}
