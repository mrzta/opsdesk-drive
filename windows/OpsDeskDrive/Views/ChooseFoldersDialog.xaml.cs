using System;
using System.Collections.Generic;
using System.Linq;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using OpsDeskDrive.Models;

namespace OpsDeskDrive.Views;

/// <summary>Lets the user pick which vault folders appear on this PC.</summary>
public sealed partial class ChooseFoldersDialog : ContentDialog
{
    private readonly Dictionary<string, CheckBox> _boxes =
        new(StringComparer.OrdinalIgnoreCase);
    private readonly Dictionary<string, List<string>> _children =
        new(StringComparer.OrdinalIgnoreCase);
    private bool _updating;

    public ChooseFoldersDialog(
        IReadOnlyList<DriveItemViewModel> folders,
        IEnumerable<string> hiddenFolderIds)
    {
        InitializeComponent();

        var hidden = new HashSet<string>(hiddenFolderIds, StringComparer.OrdinalIgnoreCase);
        var byId = folders.ToDictionary(folder => folder.NodeId, StringComparer.OrdinalIgnoreCase);
        var childMap = new Dictionary<string, List<DriveItemViewModel>>(
            StringComparer.OrdinalIgnoreCase);
        var roots = new List<DriveItemViewModel>();

        foreach (var folder in folders)
        {
            if (folder.ParentId is string parentId && byId.ContainsKey(parentId))
            {
                if (!childMap.TryGetValue(parentId, out var children))
                {
                    children = [];
                    childMap[parentId] = children;
                }
                children.Add(folder);
            }
            else
            {
                roots.Add(folder);
            }
        }

        var visited = new HashSet<string>(StringComparer.OrdinalIgnoreCase);

        void AddFolder(DriveItemViewModel folder, int depth, bool ancestorHidden)
        {
            if (!visited.Add(folder.NodeId))
            {
                return;
            }

            var effectiveHidden = ancestorHidden || hidden.Contains(folder.NodeId);
            var box = new CheckBox
            {
                Content = folder.Name,
                Name = $"FolderCheckBox_{folder.NodeId}",
                IsChecked = !effectiveHidden,
                Tag = folder.NodeId,
                Margin = new Thickness(depth * 20, 0, 0, 0),
                MinHeight = 32,
            };
            AutomationProperties.SetName(box, folder.Name);
            box.Checked += OnFolderToggled;
            box.Unchecked += OnFolderToggled;
            _boxes[folder.NodeId] = box;
            FoldersPanel.Children.Add(box);

            if (!childMap.TryGetValue(folder.NodeId, out var children))
            {
                return;
            }

            var childIds = new List<string>();
            foreach (var child in children.OrderBy(c => c.Name, StringComparer.OrdinalIgnoreCase))
            {
                childIds.Add(child.NodeId);
                AddFolder(child, depth + 1, effectiveHidden);
            }
            _children[folder.NodeId] = childIds;
        }

        foreach (var root in roots.OrderBy(f => f.Name, StringComparer.OrdinalIgnoreCase))
        {
            AddFolder(root, 0, false);
        }
        foreach (var folder in folders.OrderBy(f => f.Name, StringComparer.OrdinalIgnoreCase))
        {
            AddFolder(folder, 0, false);
        }

        if (_boxes.Count == 0)
        {
            FoldersPanel.Children.Add(new TextBlock
            {
                Text = "There are no folders in your vault yet.",
                TextWrapping = TextWrapping.Wrap,
            });
        }
    }

    /// <summary>Ids of every folder left unticked.</summary>
    public IReadOnlyList<string> HiddenFolderIds => _boxes
        .Where(pair => pair.Value.IsChecked != true)
        .Select(pair => pair.Key)
        .ToList();

    private void OnFolderToggled(object sender, RoutedEventArgs e)
    {
        if (_updating || sender is not CheckBox box || box.Tag is not string id)
        {
            return;
        }

        _updating = true;
        SetChildren(id, box.IsChecked == true);
        _updating = false;
    }

    private void SetChildren(string id, bool isChecked)
    {
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { id };
        var pending = new Stack<string>();
        pending.Push(id);
        while (pending.Count > 0)
        {
            if (!_children.TryGetValue(pending.Pop(), out var children))
            {
                continue;
            }
            foreach (var childId in children)
            {
                if (!seen.Add(childId))
                {
                    continue;
                }
                if (_boxes.TryGetValue(childId, out var child))
                {
                    child.IsChecked = isChecked;
                    pending.Push(childId);
                }
            }
        }
    }
}
