using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using Windows.ApplicationModel.DataTransfer;

namespace OpsDeskDrive.Views;

public sealed record SharedLinkRowViewModel(
    string ShareId,
    string FileName,
    string IconGlyph,
    SolidColorBrush IconBrush,
    long Created,
    long? Expires,
    string? Url,
    bool HasPassword,
    bool CanChangeEnd)
{
    public bool CanCopy => Url is not null;

    public string Details => string.Join("  \u00B7  ", new[]
    {
        $"Made {PresentationFormat.FormatUnixDate(Created)}",
        Expires is { } end ? $"Ends {PresentationFormat.FormatUnixDate(end)}" : "No end date",
        Url is null ? "Made before the app kept links, so it cannot be shown again"
            : HasPassword ? "With a password"
            : string.Empty,
    }.Where(part => part.Length > 0));

    /// <summary>Who gets in with the link, to end a sentence.</summary>
    public string Who => HasPassword ? ", with the password." : ", without an account.";
}

public sealed partial class SharedLinksPage : UserControl
{
    private readonly ObservableCollection<SharedLinkRowViewModel> _links = new();
    private static readonly DriveItemViewModel Unavailable =
        new(string.Empty, null, false, "File no longer there", string.Empty, 0, string.Empty, 0, 0);
    private DriveVaultService? _vault;
    private Action? _sessionEnded;
    private bool _loading;

    public SharedLinksPage()
    {
        InitializeComponent();
        LinksListView.ItemsSource = _links;
    }

    public void Initialize(DriveVaultService vault, Action sessionEnded)
    {
        _vault = vault;
        _sessionEnded = sessionEnded;
    }

    public void Clear()
    {
        _links.Clear();
        PageStatus.IsOpen = false;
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
            var nodes = await _vault.ListNodesAsync();
            var byId = nodes.ToDictionary(node => node.NodeId, StringComparer.Ordinal);
            var shares = await _vault.ListSharesAsync();

            _links.Clear();
            foreach (var share in shares)
            {
                var item = byId.GetValueOrDefault(share.NodeId) ?? Unavailable;
                _links.Add(new SharedLinkRowViewModel(
                    share.ShareId,
                    item.Name,
                    item.IconGlyph,
                    item.IconBrush,
                    share.Created,
                    share.Expires,
                    share.Url,
                    share.HasPassword,
                    share.CanChangeEnd));
            }

            EmptyStateText.Visibility = _links.Count == 0
                ? Visibility.Visible
                : Visibility.Collapsed;
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
                return;
            }
            PageStatus.Severity = InfoBarSeverity.Error;
            PageStatus.Title = "Could not load shared links";
            PageStatus.Message = ErrorText.FormatError(ex);
            PageStatus.IsOpen = true;
        }
        finally
        {
            _loading = false;
            RefreshButton.IsEnabled = true;
        }
    }

    private void OnCopyLinkClick(object sender, RoutedEventArgs e)
    {
        if ((sender as FrameworkElement)?.DataContext is SharedLinkRowViewModel { Url: { } url } link)
        {
            Copy(url, "Link copied", $"Anyone who has it can open {link.FileName}{link.Who}");
        }
    }

    private void Copy(string url, string title, string message)
    {
        try
        {
            var package = new DataPackage();
            package.SetText(url);
            // Not to other PCs through the cloud clipboard, as from File Explorer: the link holds the key.
            Clipboard.SetContentWithOptions(package, new ClipboardContentOptions { IsRoamable = false });
            Tell(InfoBarSeverity.Success, title, message);
        }
        catch
        {
            // Another program can hold the clipboard for a moment.
            Tell(InfoBarSeverity.Warning, "Copy the link by hand", url);
        }
    }

    private void Tell(InfoBarSeverity severity, string title, string message)
    {
        PageStatus.Severity = severity;
        PageStatus.Title = title;
        PageStatus.Message = message;
        PageStatus.IsOpen = true;
    }

    private void OnMoreClick(object sender, RoutedEventArgs e)
    {
        if (sender is not Button button || button.DataContext is not SharedLinkRowViewModel link)
        {
            return;
        }

        var menu = new MenuFlyout();
        void Add(string text, Func<SharedLinkRowViewModel, Task> run)
        {
            var item = new MenuFlyoutItem { Text = text };
            item.Click += async (_, _) => await run(link);
            menu.Items.Add(item);
        }

        if (link.Url is not null)
        {
            Add("Show QR code", ShowQrCodeAsync);
        }

        if (link.CanChangeEnd)
        {
            Add("Change end date", ChangeEndAsync);
        }

        Add("Change password", ChangePasswordAsync);
        menu.Items.Add(new MenuFlyoutSeparator());
        Add("Turn off", TurnOffAsync);
        menu.ShowAt(button);
    }

    private ContentDialog Dialog(string title, string? primary, string close, params UIElement[] content)
    {
        var panel = new StackPanel { Spacing = 12, Width = 400 };
        foreach (var part in content)
        {
            panel.Children.Add(part);
        }

        return new ContentDialog
        {
            Title = title,
            Content = panel,
            PrimaryButtonText = primary ?? string.Empty,
            CloseButtonText = close,
            DefaultButton = primary is null ? ContentDialogButton.Close : ContentDialogButton.Primary,
            XamlRoot = XamlRoot,
        };
    }

    private static TextBlock Words(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap };

    private async Task ShowQrCodeAsync(SharedLinkRowViewModel link)
    {
        if (link.Url is null ||
            QrCodeView.For(link.Url, 260, $"QR code for the link to {link.FileName}") is not { } code)
        {
            return;
        }

        code.HorizontalAlignment = HorizontalAlignment.Center;
        var words = Words($"Whoever scans it can open \"{link.FileName}\"{link.Who}");
        await DialogForm.ShowAsync(Dialog("QR code for the link", null, "Done", code, words));
    }

    private async Task ChangeEndAsync(SharedLinkRowViewModel link)
    {
        var choice = new ComboBox
        {
            Header = "Link expires",
            HorizontalAlignment = HorizontalAlignment.Stretch,
        };
        foreach (var (text, days) in new[] { ("Never", 0), ("After 1 day", 1), ("After 7 days", 7), ("After 30 days", 30) })
        {
            choice.Items.Add(new ComboBoxItem { Content = text, Tag = days });
        }

        choice.SelectedIndex = 2;
        AutomationProperties.SetName(choice, "Link expiration");
        var words = Words($"How long should the link to \"{link.FileName}\" work from now on?");
        if (await DialogForm.ShowAsync(Dialog("Change end date", "Save", "Cancel", words, choice)) != ContentDialogResult.Primary)
        {
            return;
        }

        var chosen = (choice.SelectedItem as ComboBoxItem)?.Tag is int value ? value : 0;
        long? expiresAt = chosen == 0 ? null : DateTimeOffset.UtcNow.AddDays(chosen).ToUnixTimeSeconds();
        await ChangeAsync("Could not change the end date", async vault =>
        {
            await vault.ChangeShareEndAsync(link.ShareId, expiresAt);
            Tell(InfoBarSeverity.Success, "End date changed", $"The link for {link.FileName} stays the same.");
        });
    }

    private async Task ChangePasswordAsync(SharedLinkRowViewModel link)
    {
        var box = new PasswordBox
        {
            Header = "New password",
            PlaceholderText = "Leave empty for no password",
            HorizontalAlignment = HorizontalAlignment.Stretch,
        };
        var words = Words(
            "The link changes with its password. The old link stops working, so send the new one. " +
            $"It shows \"{link.FileName}\" as it is now.");
        if (await DialogForm.ShowAsync(Dialog("Change password", "Change", "Cancel", words, box)) != ContentDialogResult.Primary)
        {
            return;
        }

        var password = string.IsNullOrEmpty(box.Password) ? null : box.Password;
        await ChangeAsync("Could not change the password", async vault =>
        {
            var made = await vault.ChangeSharePasswordAsync(link.ShareId, password);
            AppEventLog.Current.LogShareChanged(ShareAction.Removed, ShareTarget.File);
            AppEventLog.Current.LogShareChanged(
                ShareAction.Created, ShareTarget.File, hasExpiry: made.ExpiresAt.HasValue, hasPassword: password is not null);
            Copy(made.Url, "New link copied", "The old link no longer works. Send the new one.");
        });
    }

    private Task TurnOffAsync(SharedLinkRowViewModel link) =>
        ChangeAsync("Could not turn off link", async vault =>
        {
            await vault.RevokeShareAsync(link.ShareId);
            AppEventLog.Current.LogShareChanged(ShareAction.Removed, ShareTarget.File);
            Tell(InfoBarSeverity.Success, "Link turned off", $"The link for {link.FileName} no longer works.");
        });

    /// <summary>One change at a time, then the list as the server has it.</summary>
    private async Task ChangeAsync(string failed, Func<DriveVaultService, Task> change)
    {
        if (_vault is null || _loading)
        {
            return;
        }

        LinksListView.IsEnabled = false;
        try
        {
            await change(_vault);
        }
        catch (Exception ex)
        {
            if (DriveVaultService.IsUnauthorized(ex))
            {
                _sessionEnded?.Invoke();
                return;
            }
            AppEventLog.LogActionErrorOrOffline(AppAction.Share, OfflineOperation.VaultRequest, ex);
            Tell(InfoBarSeverity.Error, failed, ErrorText.FormatError(ex));
        }
        finally
        {
            LinksListView.IsEnabled = true;
        }

        // Says nothing unless it fails, so what was just said stays.
        await LoadAsync();
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        await LoadAsync();
    }
}
