using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using OpsDeskDrive.Models;
using OpsDeskDrive.Services;

namespace OpsDeskDrive;

/// <summary>The last action can be undone from the bar at the bottom, or with Ctrl+Z.</summary>
public sealed partial class MainWindow
{
    private UndoService? _undo;

    private void InitializeUndo()
    {
        _ = EnsureUndo();
    }

    private UndoService EnsureUndo()
    {
        if (_undo is null)
        {
            _undo = new UndoService(new VaultUndoOperations(_vault));
            UndoBarControl.UndoRequested += OnUndoRequested;
        }
        return _undo;
    }

    private void ClearUndoState()
    {
        _undo?.Clear();
        UndoBarControl.HideBar();
    }

    private static UndoNode ToUndoNode(DriveItemViewModel item) =>
        new(item.NodeId, item.ParentId, item.IsDir, item.Name, item.Version);

    private void RecordTrash(IReadOnlyList<DriveItemViewModel> items)
    {
        if (items.Count == 0)
        {
            return;
        }
        var message = items.Count == 1
            ? $"\"{items[0].Name}\" moved to trash"
            : $"{items.Count} items moved to trash";
        EnsureUndo().RecordTrash(items.Select(ToUndoNode).ToList(), message);
        UndoBarControl.ShowMessage(message);
    }

    private void RecordRename(DriveItemViewModel before, string newName)
    {
        var after = _all.FirstOrDefault(item =>
            string.Equals(item.NodeId, before.NodeId, StringComparison.OrdinalIgnoreCase));
        if (after is null || after.Name != newName)
        {
            return;
        }
        var message = $"\"{before.Name}\" renamed to \"{newName}\"";
        EnsureUndo().RecordRename(ToUndoNode(before), newName, after.Version, message);
        UndoBarControl.ShowMessage(message);
    }

    private void RecordMove(IReadOnlyList<DriveItemViewModel> items, string? destinationId)
    {
        if (items.Count == 0)
        {
            return;
        }

        var afterById = new Dictionary<string, DriveItemViewModel>(StringComparer.OrdinalIgnoreCase);
        foreach (var item in _all)
        {
            afterById[item.NodeId] = item;
        }

        var moves = new List<UndoMove>();
        foreach (var item in items)
        {
            if (!afterById.TryGetValue(item.NodeId, out var after))
            {
                return;
            }
            moves.Add(new UndoMove(ToUndoNode(item), after.ParentId, after.Version));
        }
        if (moves.All(move => string.Equals(
                move.Before.ParentId, move.NewParentId, StringComparison.OrdinalIgnoreCase)))
        {
            return;
        }

        var destination = destinationId is null
            ? "My Drive"
            : afterById.TryGetValue(destinationId, out var folder) ? $"\"{folder.Name}\"" : "another folder";
        var message = items.Count == 1
            ? $"\"{items[0].Name}\" moved to {destination}"
            : $"{items.Count} items moved to {destination}";
        EnsureUndo().RecordMove(moves, message);
        UndoBarControl.ShowMessage(message);
    }

    private async void OnUndoRequested(object? sender, EventArgs e) => await RunUndoAsync();

    private async void OnUndoAcceleratorInvoked(
        KeyboardAccelerator sender,
        KeyboardAcceleratorInvokedEventArgs args)
    {
        // In a text box Ctrl+Z takes back typing.
        if (VaultView.Visibility != Visibility.Visible ||
            Microsoft.UI.Xaml.Input.FocusManager.GetFocusedElement(Content.XamlRoot)
                is Microsoft.UI.Xaml.Controls.TextBox or Microsoft.UI.Xaml.Controls.PasswordBox)
        {
            return;
        }
        args.Handled = true;
        await RunUndoAsync();
    }

    private async Task RunUndoAsync()
    {
        var undo = EnsureUndo();
        if (undo.LastAction is null)
        {
            SetStatus(InfoBarSeverity.Informational, "Nothing to undo", "There is no recent change to undo.");
            return;
        }
        if (_isBusy)
        {
            SetStatus(InfoBarSeverity.Warning, "One moment", "Something else is still being finished.");
            return;
        }

        var pendingAction = undo.LastAction;
        // What is deleted after this belongs to a new series.
        _trashedInARow.Clear();
        UndoBarControl.BeginUndo();
        SetBusy(true, "Undoing");
        try
        {
            var result = await undo.UndoAsync();
            if (result.Completed && pendingAction.Kind == UndoActionKind.Trash)
            {
                AppEventLog.Current.LogItemRestored(RestoreSource.Undo, pendingAction.Entries.Count);
            }
            if (result.Completed || result.Refused)
            {
                try
                {
                    await LoadNodesInternalAsync();
                }
                catch (Exception ex) when (!DriveVaultService.IsUnauthorized(ex))
                {
                    // Still tell the user what happened to the undo itself.
                }
            }

            if (result.Completed)
            {
                SetStatus(InfoBarSeverity.Success, "Undone", result.Message);
                if (TrashPage.Visibility == Visibility.Visible)
                {
                    _ = TrashPageControl.RefreshAsync();
                }
            }
            else
            {
                SetStatus(InfoBarSeverity.Warning, "Could not undo", result.Message);
            }
        }
        catch (Exception ex) when (DriveVaultService.IsUnauthorized(ex))
        {
            OnSessionEnded();
        }
        catch (Exception ex)
        {
            AppEventLog.LogActionErrorOrOffline(AppAction.Undo, OfflineOperation.VaultRequest, ex);
            SetStatus(InfoBarSeverity.Error, "Could not undo", ErrorText.FormatError(ex));
        }
        finally
        {
            UndoBarControl.FinishUndo();
            SetBusy(false, null);
            PhotoViewerControl.TakeFocus();
        }
    }
}
