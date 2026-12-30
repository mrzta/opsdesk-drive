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
            var total = usage.LimitBytes ?? SaturatingAdd(occupied, usage.FreeBytes);
            UsageText.Text = usage.LimitBytes is { } limit
                ? $"Storage: {FormatBytes(occupied)} of {FormatBytes(limit)} used"
                : $"Storage: {FormatBytes(usage.UsedBytes)} used";
            UsageBar.Maximum = total == 0 ? 1 : (double)total;
            UsageBar.Value = total == 0 ? 0 : (double)occupied;
            BackupText.Text = PresentationFormat.ServerBackup(usage.BackupsOn, usage.LastBackup, DateTimeOffset.Now);
            BackupText.Visibility = BackupText.Text.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
            WarningText.Text = string.Join(" ", usage.Warnings);
            WarningText.Visibility = usage.Warnings.Count == 0 ? Visibility.Collapsed : Visibility.Visible;
        }
        catch (Exception ex)
        {
            UsageText.Text = $"Storage: unavailable - {DriveVaultService.FormatError(ex)}";
            UsageBar.Value = 0;
        }
        finally
        {
            _loading = false;
        }
    }

    /// <summary>Made-up numbers for the pictures of the app.</summary>
    public void ShowSample()
    {
        UsageText.Text = "Storage: 212 GB used";
        UsageBar.Maximum = 1000;
        UsageBar.Value = 212;
        var now = DateTimeOffset.Now;
        BackupText.Text = PresentationFormat.ServerBackup(true, now.AddHours(-5), now);
        BackupText.Visibility = Visibility.Visible;
    }

    private static string FormatBytes(ulong bytes)
    {
        if (bytes >= 1UL << 40)
        {
            return $"{bytes / (1024.0 * 1024.0 * 1024.0 * 1024.0):0.##} TB";
        }
        if (bytes >= 1UL << 30)
        {
            return $"{bytes / (1024.0 * 1024.0 * 1024.0):0.##} GB";
        }
        if (bytes >= 1UL << 20)
        {
            return $"{bytes / (1024.0 * 1024.0):0.#} MB";
        }
        if (bytes >= 1UL << 10)
        {
            return $"{bytes / 1024.0:0} KB";
        }
        return $"{bytes} bytes";
    }

    private static ulong SaturatingAdd(ulong left, ulong right) =>
        left > ulong.MaxValue - right ? ulong.MaxValue : left + right;
}
