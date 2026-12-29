using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;

namespace OpsDeskDrive.Views;

public sealed partial class MoveDialog : ContentDialog
{
    private readonly IReadOnlyList<DriveItemViewModel> _all;
    private readonly IReadOnlyList<DriveItemViewModel> _moving;
    private readonly HashSet<string> _excluded = new(StringComparer.OrdinalIgnoreCase);

    public InfoBar ProblemBar => MoveProblemBar;
    public ProgressBar BusyBar => MoveBusyBar;
    public string? SelectedFolderId { get; private set; }

    public MoveDialog(
        IReadOnlyList<DriveItemViewModel> all,
        IReadOnlyList<DriveItemViewModel> moving,
        string? currentFolderId)
    {
        InitializeComponent();
        _all = all;
        _moving = moving;
        SelectedFolderId = currentFolderId;

        foreach (var item in moving)
        {
            _excluded.Add(item.NodeId);
        }
        foreach (var item in moving.Where(item => item.IsDir))
        {
            AddDescendants(item.NodeId);
        }

        var byId = all.ToDictionary(item => item.NodeId, StringComparer.OrdinalIgnoreCase);
        var children = new Dictionary<string, List<DriveItemViewModel>>(StringComparer.OrdinalIgnoreCase);
        var roots = new List<DriveItemViewModel>();
        foreach (var folder in all.Where(item => item.IsDir))
        {
            if (folder.ParentId is string parentId && byId.ContainsKey(parentId))
            {
                if (!children.TryGetValue(parentId, out var list))
                {
                    list = [];
                    children[parentId] = list;
                }
                list.Add(folder);
            }
            else
            {
                roots.Add(folder);
            }
        }

        var root = new RadioButton
        {
            Content = "My Drive",
            GroupName = "MoveDestination",
            IsChecked = currentFolderId is null,
            Tag = null,
            MinHeight = 32,
        };
        root.Checked += OnDestinationChecked;
        FolderTreePanel.Children.Add(root);

        void AddFolder(DriveItemViewModel folder, int depth)
        {
            if (_excluded.Contains(folder.NodeId))
            {
                return;
            }
            var radio = new RadioButton
            {
                Content = folder.Name,
                GroupName = "MoveDestination",
                IsChecked = StringComparer.OrdinalIgnoreCase.Equals(folder.NodeId, currentFolderId),
                Tag = folder.NodeId,
                Margin = new Thickness(20 + depth * 20, 0, 0, 0),
                MinHeight = 32,
            };
            radio.Checked += OnDestinationChecked;
            FolderTreePanel.Children.Add(radio);
            if (children.TryGetValue(folder.NodeId, out var list))
            {
                foreach (var child in list.OrderBy(item => item.Name, StringComparer.OrdinalIgnoreCase))
                {
                    AddFolder(child, depth + 1);
                }
            }
        }

        foreach (var folder in roots.OrderBy(item => item.Name, StringComparer.OrdinalIgnoreCase))
        {
            AddFolder(folder, 0);
        }
    }

    private void AddDescendants(string folderId)
    {
        foreach (var item in _all)
        {
            if (item.ParentId == folderId)
            {
                _excluded.Add(item.NodeId);
                if (item.IsDir)
                {
                    AddDescendants(item.NodeId);
                }
            }
        }
    }

    private void OnDestinationChecked(object sender, RoutedEventArgs e)
    {
        if (sender is RadioButton radio)
        {
            SelectedFolderId = radio.Tag as string;
        }
    }

    public string? CheckDestination()
    {
        var proposedNames = _moving
            .Where(item => item.ParentId != SelectedFolderId)
            .Select(item => item.Name)
            .ToList();

        foreach (var name in proposedNames)
        {
            if (proposedNames.Count(other => string.Equals(other, name, StringComparison.OrdinalIgnoreCase)) > 1)
            {
                return "Two selected items have the same name.";
            }
        }

        foreach (var item in _all.Where(item => item.ParentId == SelectedFolderId &&
                                               !_moving.Any(moving => moving.NodeId == item.NodeId)))
        {
            if (proposedNames.Any(name => string.Equals(name, item.Name, StringComparison.OrdinalIgnoreCase)))
            {
                return "An item with that name already exists in the destination.";
            }
        }
        return null;
    }
}
