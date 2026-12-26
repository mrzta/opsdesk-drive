using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

public sealed partial class VersionsDialog : ContentDialog
{
    private readonly DriveVaultService _vault;
    private readonly string _nodeId;
    private readonly ObservableCollection<VersionItemViewModel> _versions = new();
    private bool _isRestoring;

    public VersionsDialog(DriveVaultService vault, string nodeId, string fileName)
    {
        InitializeComponent();
        _vault = vault;
        _nodeId = nodeId;
        Title = $"Version history - {fileName}";
        VersionsListView.ItemsSource = _versions;
        IsPrimaryButtonEnabled = false;
        _ = LoadVersionsAsync();
    }

    private async Task LoadVersionsAsync()
    {
        try
        {
            var versions = await _vault.ListVersionsAsync(_nodeId);
            _versions.Clear();
            foreach (var version in versions)
            {
                _versions.Add(new VersionItemViewModel(
                    version.Version,
                    version.SizeBytes,
                    version.ReplacedAtUnix));
            }

            EmptyStateText.Text = _versions.Count == 0
                ? "There are no kept versions."
                : string.Empty;
            EmptyStateText.Visibility = _versions.Count == 0
                ? Visibility.Visible
                : Visibility.Collapsed;
        }
        catch (Exception ex)
        {
            EmptyStateText.Text = $"Could not load versions: {DriveVaultService.FormatError(ex)}";
            EmptyStateText.Visibility = Visibility.Visible;
        }
    }

    private void OnVersionSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_isRestoring)
        {
            IsPrimaryButtonEnabled = VersionsListView.SelectedItem is VersionItemViewModel;
        }
    }

    private async void OnRestoreClick(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        if (VersionsListView.SelectedItem is not VersionItemViewModel selected)
        {
            return;
        }

        args.Cancel = true;
        if (_isRestoring)
        {
            return;
        }

        var deferral = args.GetDeferral();
        _isRestoring = true;
        IsPrimaryButtonEnabled = false;
        RestoreStatusBar.IsOpen = true;
        RestoreStatusBar.Severity = InfoBarSeverity.Informational;
        RestoreStatusBar.Title = "Restoring...";
        RestoreStatusBar.Message = $"Restoring version {selected.Version}.";

        try
        {
            await _vault.RestoreVersionAsync(_nodeId, selected.Version);
            RestoreStatusBar.Severity = InfoBarSeverity.Success;
            RestoreStatusBar.Title = "Restored";
            RestoreStatusBar.Message = $"Version {selected.Version} is now the current version.";
            args.Cancel = false;
        }
        catch (Exception ex)
        {
            RestoreStatusBar.Severity = InfoBarSeverity.Error;
            RestoreStatusBar.Title = "Could not restore";
            RestoreStatusBar.Message = DriveVaultService.FormatError(ex);
        }
        finally
        {
            _isRestoring = false;
            deferral.Complete();
        }
    }

    public sealed record VersionItemViewModel(
        ulong Version,
        ulong SizeBytes,
        long ReplacedAtUnix)
    {
        public string VersionLabel => $"v{Version}";

        public string FormattedSize => FormatBytes(SizeBytes);

        public string FormattedReplacedAt =>
            DateTimeOffset.FromUnixTimeSeconds(ReplacedAtUnix)
                .ToLocalTime()
                .ToString("yyyy-MM-dd HH:mm:ss");

        private static string FormatBytes(ulong bytes)
        {
            const double KiB = 1024.0;
            const double MiB = KiB * 1024.0;
            const double GiB = MiB * 1024.0;

            return bytes switch
            {
                >= (ulong)GiB => $"{bytes / GiB:F2} GiB",
                >= (ulong)MiB => $"{bytes / MiB:F2} MiB",
                >= (ulong)KiB => $"{bytes / KiB:F1} KiB",
                _ => $"{bytes} B",
            };
        }
    }
}
