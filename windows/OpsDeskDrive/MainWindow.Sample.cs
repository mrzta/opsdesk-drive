using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive;

/// <summary>
/// Pages filled with made-up files, for the pictures the build takes of the app: started with
/// --sample=NAME, it connects to nothing and saves nothing.
/// </summary>
public sealed partial class MainWindow
{
    public void ShowSample(string name)
    {
        // Not the address of whoever is signed in on this PC.
        AuthEmailBox.Text = "me@example.com";
        if (name == "sign-in")
        {
            return;
        }
        if (name == "link-sign-in")
        {
            if (Content.XamlRoot is null)
            {
                ((Microsoft.UI.Xaml.FrameworkElement)Content).Loaded += (_, _) => ShowSample(name);
                return;
            }
            _ = new Views.DeviceLinkDialog().SignInAsync(
                Content.XamlRoot, "drive.example.com", () => Task.FromResult<IDeviceLinkWait>(new SampleDeviceLink()));
            return;
        }

        var now = DateTimeOffset.Now.ToUnixTimeSeconds();
        DriveItemViewModel Item(string id, string itemName, bool isDir, ulong size, int daysAgo, string? parent = null) =>
            new(id, parent, isDir, itemName, itemName, size, string.Empty, 1, now - daysAgo * 86400);

        AccountText.Text = "me@example.com";
        FolderLocationText.Text = @"C:\Users\me\OpsDesk Drive";
        TwoStepStatusText.Text = "On - 8 backup codes remaining";
        TwoStepActionButton.Content = "Turn off";
        RetentionCardControl.ShowSample();
        PhotoSearchCardControl.ShowSample();
        StorageUsageFooter.ShowSample();
        ShowView(VaultView);
        if (Content.XamlRoot is null)
        {
            // Dialogs need the window to be laid out first.
            ((Microsoft.UI.Xaml.FrameworkElement)Content).Loaded += (_, _) => ShowSample(name);
            return;
        }
        MainNavigation.SelectedItem = name switch
        {
            "settings" or "update" => SettingsNavItem,
            "people" or "invite" or "invitation" or "mail" or "remove-person" => PeopleNavItem,
            _ when name.StartsWith("shared", StringComparison.Ordinal) => SharedFoldersNavItem,
            _ when name.StartsWith("console", StringComparison.Ordinal) => PeopleNavItem,
            "photos" or "albums" or "photo" or "photos-small" => PhotosNavItem,
            _ => FilesNavItem,
        };
        if (name is "photos" or "albums" or "photo" or "photos-small")
        {
            ShowSamplePhotos(name);
        }
        if (name != "empty")
        {
            DriveItemViewModel[] sample =
            [
                Item("1", "Photos", true, 0, 3),
                Item("2", "Work", true, 0, 12),
                Item("3", "Invoice December.pdf", false, 1_240_000, 0),
                Item("4", "Holiday video.mp4", false, 734_000_000, 1),
                Item("5", "Budget 2027.xlsx", false, 48_200, 5),
                Item("6", "Garden.jpg", false, 3_900_000, 40),
                Item("7", "Notes.txt", false, 900, 0),
                Item("8", "2026", true, 0, 3, "1"),
            ];
            SetAll(sample);
        }
        ShowFolder(null);
        if (name.StartsWith("shared", StringComparison.Ordinal))
        {
            SharedFoldersPageControl.ShowSample(name, _all);
        }
        SyncCard.ShowSample();
        if (name == "files")
        {
            FilesListView.SelectedItem = _shown[2];
            SetStatus(InfoBarSeverity.Success, "1 file uploaded");
        }
        if (name == "update")
        {
            _pendingUpdate = new("v9.9.9", new Version(9, 9, 9), "", "", "", 70_000_000, "", "", "");
            ShowUpdateState(UpdateState.Ready);
            SettingsPage.UpdateLayout();
            SettingsPage.ChangeView(null, SettingsPage.ScrollableHeight, null, disableAnimation: true);
        }
        else
        {
            if (name == "new-key")
            {
                MainNavigation.SelectedItem = SettingsNavItem;
                _ = new Views.NewRecoveryKeyDialog().AskAsync(Content.XamlRoot, () => Task.CompletedTask);
            }
            if (name == "invited")
            {
                _ = new Views.OwnPasswordDialog("drive.example.com", "anna").AskAsync(Content.XamlRoot, () => Task.CompletedTask);
            }
            if (name == "share-existing")
            {
                _ = ShareWithPeopleAsync(_all.First(item => item.IsDir));
            }
            if (name == "own-password")
            {
                _ = new Views.OwnPasswordDialog("admin").AskAsync(Content.XamlRoot, () => Task.CompletedTask);
            }
            if (name == "link-add")
            {
                ShowPage("Devices");
                _ = new Views.DeviceLinkDialog().AddAsync(Content.XamlRoot, new SampleDeviceLink());
            }
            var console = name.StartsWith("console", StringComparison.Ordinal);
            if (console || name is "people" or "invite" or "invitation" or "mail" or "remove-person")
            {
                PeopleNavItem.Visibility = Microsoft.UI.Xaml.Visibility.Visible;
                PeoplePageControl.ShowSample(console ? name : "people", SampleNumber("--sample-scroll="));
                ShowPage("People");
                const string code = "K7QF-92MD-WX4T-HB3N";
                var invitation = new OpsDesk.Drive.Ffi.Invitation(
                    "4", code, $"https://drive.example.com/join#{code}", DateTimeOffset.Now.AddDays(7).ToUnixTimeMilliseconds());
                Func<Task> nothing = () => Task.CompletedTask;
                _ = name switch
                {
                    "invite" => new Views.PersonDialog().AskAsync(Content.XamlRoot, nothing),
                    "invitation" => Views.DialogForm.ShowAsync(new Views.InvitationDialog(
                        invitation, "Mia", "mia@example.com", true, _ => Task.CompletedTask) { XamlRoot = Content.XamlRoot }),
                    "mail" => new Views.MailSettingsDialog(null, true).AskAsync(Content.XamlRoot, nothing),
                    "remove-person" => new Views.RemovePersonDialog(new OpsDesk.Drive.Ffi.PersonSummary(
                        "1", "Ben", null, null, 91UL << 30, 1, 1, null, 0, 1, null, false)).AskAsync(Content.XamlRoot, nothing),
                    _ => Task.CompletedTask,
                };
            }
            if (name == "lost-device")
            {
                MainNavigation.SelectedItem = SettingsNavItem;
                _ = Views.ChangePasswordDialog.ForLostDevice().AskAsync(Content.XamlRoot, () => Task.CompletedTask);
            }
            if (name == "delete-account")
            {
                MainNavigation.SelectedItem = SettingsNavItem;
                _ = new Views.DeleteAccountDialog(serverMakesBackups: true).AskAsync(
                    Content.XamlRoot, () => Task.CompletedTask);
            }
            if (name == "older-copy")
            {
                _ = Views.OlderCopyDialog.AskAsync(Content.XamlRoot);
            }
            if (name == "recovery-key")
            {
                const string key = "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345-6789-ABCD-EFGH-JKLM-NPQR";
                _ = Views.DialogForm.ShowAsync(new Views.RecoveryKeyDialog(key, AppWindow.Id) { XamlRoot = Content.XamlRoot });
            }
            _lastUpdateCheck = DateTime.Now;
            ShowUpdateState(UpdateState.UpToDate);
        }
        if (SampleNumber("--sample-text=") is > 1 and var larger)
        {
            // Close to what "Text size" in the settings of Windows does, without changing them on this PC.
            DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () => Enlarge(Content, larger));
        }
    }

    /// <summary>A code that leads nowhere, and after a moment a device that scanned it.</summary>
    private sealed class SampleDeviceLink : IDeviceLinkWait, IDeviceLinkOffer
    {
        private int _asked;

        public string Text => $"OpsDesk Drive sign-in, scan it in the app: drive.example.com ask.{new string('0', 32)}.{new string('A', 43)}";

        public string Digits => "407 219";

        public TimeSpan GoodFor => TimeSpan.FromMinutes(5);

        public Task<LinkedSignIn?> CollectAsync() =>
            Task.FromResult(++_asked < 5 ? null : new LinkedSignIn(string.Empty, string.Empty, "me@example.com"));

        public Task TurnDownAsync() => Task.CompletedTask;

        public Task<(string Text, TimeSpan GoodFor)> StartAsync() => Task.FromResult((Text, GoodFor));

        public Task<string?> DigitsAsync() => Task.FromResult(++_asked < 5 ? null : Digits);

        public Task ApproveAsync(string digits, string password) => Task.CompletedTask;

        public Task<bool> RefuseAsync() => Task.FromResult(true);

        public void Dispose()
        {
        }
    }

    /// <summary>A number given with the sample, such as --sample-scroll=0.5. Zero without it.</summary>
    private static double SampleNumber(string option) =>
        Environment.GetCommandLineArgs().FirstOrDefault(arg => arg.StartsWith(option, StringComparison.Ordinal)) is { } given &&
        double.TryParse(given[option.Length..], System.Globalization.CultureInfo.InvariantCulture, out var number)
            ? number
            : 0;

    private static void Enlarge(Microsoft.UI.Xaml.DependencyObject from, double times)
    {
        if (from is TextBlock text)
        {
            text.FontSize *= times;
        }
        for (var at = 0; at < Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChildrenCount(from); at++)
        {
            Enlarge(Microsoft.UI.Xaml.Media.VisualTreeHelper.GetChild(from, at), times);
        }
    }
}
