using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>Asks for one of the own albums, or for the name of a new one.</summary>
internal static class AlbumDialog
{
    private const int LongestName = 100;

    public static async Task<string?> AskAsync(XamlRoot root, IReadOnlyList<PhotoAlbum> albums)
    {
        var name = new TextBox { Header = "New album", PlaceholderText = "Name", MaxLength = LongestName };
        var own = albums.Where(album => album.Own).ToList();
        var list = new ListView
        {
            Header = own.Count > 0 ? new TextBlock { Text = "Your albums", Margin = new Thickness(0, 0, 0, 4) } : null,
            ItemsSource = own.Select(album => $"{album.Name}  ({album.Photos.Count:N0})").ToList(),
            SelectionMode = ListViewSelectionMode.Single,
            MaxHeight = 280,
        };
        var panel = new StackPanel { Spacing = 16, MinWidth = 360 };
        panel.Children.Add(name);
        panel.Children.Add(list);
        var dialog = new ContentDialog
        {
            Title = "Add to an album",
            Content = panel,
            PrimaryButtonText = "Add",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            IsPrimaryButtonEnabled = false,
            XamlRoot = root,
        };
        name.TextChanged += (_, _) =>
        {
            if (name.Text.Length > 0)
            {
                list.SelectedIndex = -1;
            }
            dialog.IsPrimaryButtonEnabled = name.Text.Trim().Length > 0 || list.SelectedIndex >= 0;
        };
        list.SelectionChanged += (_, _) =>
        {
            if (list.SelectedIndex >= 0)
            {
                name.Text = string.Empty;
            }
            dialog.IsPrimaryButtonEnabled = name.Text.Trim().Length > 0 || list.SelectedIndex >= 0;
        };
        if (await DialogForm.ShowAsync(dialog) != ContentDialogResult.Primary)
        {
            return null;
        }
        return list.SelectedIndex >= 0 ? own[list.SelectedIndex].Name : name.Text.Trim();
    }

    public static async Task<string?> AskNameAsync(XamlRoot root, string title, string action, string before)
    {
        var name = new TextBox { Text = before, MaxLength = LongestName, MinWidth = 340 };
        name.SelectAll();
        var dialog = new ContentDialog
        {
            Title = title,
            Content = name,
            PrimaryButtonText = action,
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = root,
        };
        name.TextChanged += (_, _) => dialog.IsPrimaryButtonEnabled = name.Text.Trim().Length > 0;
        return await DialogForm.ShowAsync(dialog) == ContentDialogResult.Primary && name.Text.Trim().Length > 0
            ? name.Text.Trim()
            : null;
    }
}
