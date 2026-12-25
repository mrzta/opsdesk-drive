using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace OpsDeskDrive;

public sealed partial class MainWindow : Window
{
    private readonly DriveVaultService _vault = new();
    private readonly ObservableCollection<DriveItemViewModel> _items = new();
    private bool _isBusy;

    public MainWindow()
    {
        InitializeComponent();
        SystemBackdrop = new MicaBackdrop();
        FilesListView.ItemsSource = _items;
        Closed += (_, _) => _vault.Dispose();
    }

    private async void OnConnectAndRefreshClick(object sender, RoutedEventArgs e)
    {
        if (!TryConnectFromInputs())
        {
            return;
        }

        await RefreshFilesAsync();
    }

    private async void OnInitKeystoreClick(object sender, RoutedEventArgs e)
    {
        if (!TryConnectFromInputs())
        {
            return;
        }

        await RunBusyAsync("Initializing post-quantum keystore...", async () =>
        {
            try
            {
                await _vault.InitKeystoreAsync(force: false);
                SetStatus(InfoBarSeverity.Success, "Keystore initialized", "Created ML-KEM-1024 + X25519 + Argon2id keystore on server.");
            }
            catch (Exception ex) when (DriveVaultService.IsKeystoreAlreadyExists(ex))
            {
                var confirm = new ContentDialog
                {
                    Title = "Keystore Already Exists",
                    Content = "A keystore already exists on this server. Overwriting it will make previously encrypted files undecryptable unless you backed up the old key. Overwrite anyway?",
                    PrimaryButtonText = "Overwrite",
                    CloseButtonText = "Cancel",
                    DefaultButton = ContentDialogButton.Close,
                    XamlRoot = Content.XamlRoot,
                };

                if (await confirm.ShowAsync() == ContentDialogResult.Primary)
                {
                    await _vault.InitKeystoreAsync(force: true);
                    SetStatus(InfoBarSeverity.Success, "Keystore overwritten", "Initialized a fresh post-quantum keystore.");
                }
                else
                {
                    SetStatus(InfoBarSeverity.Informational, "Cancelled", "Existing keystore was preserved.");
                }
            }
        });
    }

    private async void OnUploadClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected && !TryConnectFromInputs())
        {
            return;
        }

        var picker = new FileOpenPicker();
        picker.FileTypeFilter.Add("*");
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));

        var file = await picker.PickSingleFileAsync();
        if (file is null)
        {
            return;
        }

        var resume = ResumeToggle.IsOn;
        await RunBusyAsync($"Encrypting and uploading '{file.Name}'...", async () =>
        {
            var res = await _vault.UploadFileAsync(
                file.Path,
                file.Name,
                file.ContentType ?? string.Empty,
                parentId: null,
                resume: resume);

            SetStatus(
                InfoBarSeverity.Success,
                $"Uploaded {file.Name}",
                $"node={res.NodeId} | chunks={res.ChunkCount} (skipped {res.ResumedSkippedChunks}) | blake3={res.Blake3Hash[..16]}...");

            await LoadNodesInternalAsync();
        });
    }

    private async void OnDownloadClick(object sender, RoutedEventArgs e)
    {
        if (FilesListView.SelectedItem is not DriveItemViewModel selected || selected.IsDir)
        {
            return;
        }

        var picker = new FileSavePicker
        {
            SuggestedFileName = selected.Name,
        };
        var ext = Path.GetExtension(selected.Name);
        if (!string.IsNullOrEmpty(ext))
        {
            picker.FileTypeChoices.Add(
                $"{ext.TrimStart('.').ToUpperInvariant()} File",
                new List<string> { ext });
        }
        else
        {
            picker.FileTypeChoices.Add("Binary File", new List<string> { ".bin" });
        }
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));

        var dest = await picker.PickSaveFileAsync();
        if (dest is null)
        {
            return;
        }

        await RunBusyAsync($"Downloading and verifying '{selected.Name}'...", async () =>
        {
            await _vault.DownloadFileAsync(selected.NodeId, dest.Path);
            SetStatus(
                InfoBarSeverity.Success,
                $"Downloaded {selected.Name}",
                $"Decrypted and BLAKE3-verified -> {dest.Path}");
        });
    }

    private async void OnDeleteClick(object sender, RoutedEventArgs e)
    {
        if (FilesListView.SelectedItem is not DriveItemViewModel selected)
        {
            return;
        }

        var confirm = new ContentDialog
        {
            Title = "Delete Node",
            Content = $"Soft-delete '{selected.Path}' ({selected.NodeId})? A DELETE sync event will be appended and orphaned blobs will be reclaimed after the server GC grace period.",
            PrimaryButtonText = "Delete",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = Content.XamlRoot,
        };

        if (await confirm.ShowAsync() != ContentDialogResult.Primary)
        {
            return;
        }

        await RunBusyAsync($"Deleting '{selected.Name}'...", async () =>
        {
            await _vault.DeleteNodeAsync(selected.NodeId);
            SetStatus(InfoBarSeverity.Success, "Deleted", $"Soft-deleted {selected.Path}");
            await LoadNodesInternalAsync();
        });
    }

    private async void OnChangesClick(object sender, RoutedEventArgs e)
    {
        if (!_vault.IsConnected)
        {
            return;
        }

        IReadOnlyList<SyncEventViewModel>? events = null;
        await RunBusyAsync("Fetching delta sync log...", async () =>
        {
            events = await _vault.ListChangesAsync(sinceSeq: 0, limit: 100);
        });

        if (events is null)
        {
            return;
        }

        var logBody = events.Count == 0
            ? "No sync events recorded yet."
            : string.Join(Environment.NewLine, events.Select(ev => ev.SummaryLine));

        var dialog = new ContentDialog
        {
            Title = $"Delta Sync Log ({events.Count} events)",
            Content = new ScrollViewer
            {
                MaxHeight = 400,
                Content = new TextBlock
                {
                    Text = logBody,
                    FontFamily = new FontFamily("Consolas"),
                    IsTextSelectionEnabled = true,
                },
            },
            CloseButtonText = "Close",
            XamlRoot = Content.XamlRoot,
        };
        await dialog.ShowAsync();
    }

    private void OnFileSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        UpdateActionButtons();
    }

    private bool TryConnectFromInputs()
    {
        try
        {
            var suite = _vault.Connect(ServerUrlBox.Text, ApiTokenBox.Password, PasswordBox.Password);
            CipherSuiteText.Text = $"Cipher Suite: {suite}";
            UpdateActionButtons();
            return true;
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Connection failed", DriveVaultService.FormatError(ex));
            return false;
        }
    }

    private Task RefreshFilesAsync() =>
        RunBusyAsync("Unlocking vault and decrypting file list...", async () =>
        {
            await LoadNodesInternalAsync();
            SetStatus(InfoBarSeverity.Success, "Vault unlocked", $"Loaded {_items.Count} decrypted node(s).");
        });

    private async Task LoadNodesInternalAsync()
    {
        var nodes = await _vault.ListNodesAsync();
        _items.Clear();
        foreach (var node in nodes)
        {
            _items.Add(node);
        }
        EmptyStateText.Visibility = _items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        EmptyStateText.Text = _items.Count == 0
            ? "Your vault is empty. Click Upload File... to encrypt and upload your first file."
            : string.Empty;
        UpdateActionButtons();
    }

    private async Task RunBusyAsync(string statusMessage, Func<Task> action)
    {
        if (_isBusy)
        {
            return;
        }

        SetBusy(true, statusMessage);
        try
        {
            await action();
        }
        catch (Exception ex)
        {
            SetStatus(InfoBarSeverity.Error, "Operation failed", DriveVaultService.FormatError(ex));
        }
        finally
        {
            SetBusy(false, null);
        }
    }

    private void SetBusy(bool busy, string? message)
    {
        _isBusy = busy;
        BusyRing.IsActive = busy;
        BusyRing.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
        ConnectButton.IsEnabled = !busy;
        InitKeyButton.IsEnabled = !busy;
        if (busy && message is not null)
        {
            SetStatus(InfoBarSeverity.Informational, "Working...", message);
        }
        UpdateActionButtons();
    }

    private void UpdateActionButtons()
    {
        var ready = !_isBusy && _vault.IsConnected;
        var selected = FilesListView.SelectedItem as DriveItemViewModel;
        UploadButton.IsEnabled = ready;
        ChangesButton.IsEnabled = ready;
        DownloadButton.IsEnabled = ready && selected is { IsDir: false };
        DeleteButton.IsEnabled = ready && selected is not null;
    }

    private void SetStatus(InfoBarSeverity severity, string title, string message)
    {
        StatusBar.Severity = severity;
        StatusBar.Title = title;
        StatusBar.Message = message;
    }
}
