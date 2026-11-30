using System.Runtime.InteropServices;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    [DllImport("user32.dll")]
    private static extern short GetAsyncKeyState(int vKey);

    private static bool IsCtrlDown() => (GetAsyncKeyState((int)VirtualKey.Control) & 0x8000) != 0;

    private bool DriveBrowserActive => NavView.Visibility == Visibility.Visible && DrivePage.Visibility == Visibility.Visible;

    // ── Navigation history ────────────────────────────────────────────────

    private void NavigateToFolder(string id, bool recordHistory = true)
    {
        if (!string.IsNullOrEmpty(id) && (!_foldersById.TryGetValue(id, out var folder) || folder.Tombstoned))
        {
            id = string.Empty;
        }
        if (id == _cwd) return;
        if (recordHistory)
        {
            _navBack.Add(_cwd);
            _navFwd.Clear();
        }
        _cwd = id;
        ClearEntrySelection();
        RebuildVisibleEntries();
    }

    private void NavigateBack()
    {
        if (!DriveBrowserActive) return;
        if (_navBack.Count > 0)
        {
            var prev = _navBack[^1];
            _navBack.RemoveAt(_navBack.Count - 1);
            _navFwd.Add(_cwd);
            _cwd = prev;
            ClearEntrySelection();
            RebuildVisibleEntries();
        }
        else
        {
            GoUpOneFolder();
        }
    }

    private void NavigateForward()
    {
        if (!DriveBrowserActive || _navFwd.Count == 0) return;
        var next = _navFwd[^1];
        _navFwd.RemoveAt(_navFwd.Count - 1);
        _navBack.Add(_cwd);
        _cwd = next;
        ClearEntrySelection();
        RebuildVisibleEntries();
    }

    private void GoUpOneFolder()
    {
        if (!string.IsNullOrEmpty(_cwd) && _foldersById.TryGetValue(_cwd, out var folder))
        {
            NavigateToFolder(folder.Parent);
        }
    }

    private void SelectEntryAfterRebuild(string id)
    {
        var vm = _visibleEntries.FirstOrDefault(e => e.Id == id);
        if (vm is null) return;
        if (_gridView)
        {
            EntriesGridView.SelectedItem = vm;
            EntriesGridView.ScrollIntoView(vm);
        }
        else
        {
            EntriesListView.SelectedItem = vm;
            EntriesListView.ScrollIntoView(vm);
        }
        UpdateSelectionActionBar();
    }

    // ── Keyboard and mouse shortcuts ──────────────────────────────────────

    private static bool IsTextInputSource(object? source) => source is TextBox or Microsoft.UI.Xaml.Controls.PasswordBox or AutoSuggestBox or NumberBox;

    private void RootGrid_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (ViewerOverlay.Visibility == Visibility.Visible && TryHandleViewerKey(e))
        {
            return;
        }

        if (!DriveBrowserActive || IsTextInputSource(e.OriginalSource))
        {
            return;
        }

        var ctrl = IsCtrlDown();
        var handled = true;
        if (ctrl)
        {
            switch (e.Key)
            {
                case VirtualKey.A:
                    SelectAllEntries();
                    break;
                case VirtualKey.C:
                    CopySelectionToClipboard(cut: false);
                    break;
                case VirtualKey.X:
                    CopySelectionToClipboard(cut: true);
                    break;
                case VirtualKey.V:
                    PasteClipboardIntoCurrentTarget();
                    break;
                case VirtualKey.F:
                    SearchBox.Focus(FocusState.Programmatic);
                    SearchBox.Text = SearchBox.Text;
                    break;
                case VirtualKey.L:
                    EnterPathEditMode();
                    break;
                case VirtualKey.R:
                    _core.Sync();
                    break;
                default:
                    handled = false;
                    break;
            }
        }
        else
        {
            switch (e.Key)
            {
                case VirtualKey.Delete:
                    var selected = SelectedEntries();
                    if (selected.Count > 0) _ = ShowDeleteConfirmAsync(selected);
                    break;
                case VirtualKey.Back:
                    GoUpOneFolder();
                    break;
                case VirtualKey.Enter:
                    var first = SelectedEntries().FirstOrDefault();
                    if (first is not null) OpenEntry(first);
                    break;
                case VirtualKey.Escape:
                    if (SelectedEntries().Count > 0) ClearEntrySelection();
                    break;
                case VirtualKey.F2:
                    var one = SelectedEntries().FirstOrDefault();
                    if (one is not null && SelectedEntries().Count == 1) _ = ShowRenameDialogAsync(one);
                    break;
                case VirtualKey.F5:
                    _core.Sync();
                    break;
                case VirtualKey.Up:
                    MoveEntrySelection(-1);
                    break;
                case VirtualKey.Down:
                    MoveEntrySelection(1);
                    break;
                case VirtualKey.Left:
                    MoveEntrySelection(_gridView ? -1 : 0);
                    break;
                case VirtualKey.Right:
                    MoveEntrySelection(_gridView ? 1 : 0);
                    break;
                default:
                    handled = false;
                    break;
            }
        }

        e.Handled = handled;
    }

    private void RootGrid_PointerPressed(object sender, PointerRoutedEventArgs e)
    {
        if (!DriveBrowserActive) return;
        var kind = e.GetCurrentPoint(RootGrid).Properties.PointerUpdateKind;
        if (kind == PointerUpdateKind.XButton1Pressed)
        {
            NavigateBack();
            e.Handled = true;
        }
        else if (kind == PointerUpdateKind.XButton2Pressed)
        {
            NavigateForward();
            e.Handled = true;
        }
    }

    private void MoveEntrySelection(int delta)
    {
        if (delta == 0 || _visibleEntries.Count == 0) return;
        var current = SelectedEntries().FirstOrDefault();
        var index = current is null ? -1 : _visibleEntries.IndexOf(current);
        var next = Math.Clamp(index + delta, 0, _visibleEntries.Count - 1);
        var vm = _visibleEntries[next];
        if (_gridView)
        {
            EntriesGridView.SelectedItem = vm;
            EntriesGridView.ScrollIntoView(vm);
        }
        else
        {
            EntriesListView.SelectedItem = vm;
            EntriesListView.ScrollIntoView(vm);
        }
    }

    private void SelectAllEntries()
    {
        var control = _gridView ? (ListViewBase)EntriesGridView : EntriesListView;
        control.SelectedItems.Clear();
        foreach (var entry in _visibleEntries)
        {
            control.SelectedItems.Add(entry);
        }
        UpdateSelectionActionBar();
    }

    private void ClearEntrySelection()
    {
        EntriesListView.SelectedItems.Clear();
        EntriesGridView.SelectedItems.Clear();
        UpdateSelectionActionBar();
    }

    private void NavigateToSearchResult(DriveEntryViewModel item)
    {
        var id = item.Id;
        var parent = item.Parent;
        _searchQuery = string.Empty;
        SearchBox.Text = string.Empty;
        NavigateToFolder(parent);
        SelectEntryAfterRebuild(id);
    }

    private void OpenEntry(DriveEntryViewModel item)
    {
        if (!string.IsNullOrWhiteSpace(_searchQuery) && item.Parent != _cwd)
        {
            NavigateToSearchResult(item);
            return;
        }

        if (item.IsFolder)
        {
            NavigateToFolder(item.Id);
        }
        else if (item.IsImage || item.HasPreview || item.IsVideo)
        {
            OpenViewer(item.Id);
        }
        else
        {
            _ = DownloadEntryAsync(item);
        }
    }

    // ── Selection action bar ──────────────────────────────────────────────

    private void Entries_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        UpdateSelectionActionBar();
        if (!string.IsNullOrWhiteSpace(_searchQuery))
        {
            var selected = SelectedEntries();
            if (selected.Count == 1 && selected[0].Parent != _cwd)
            {
                NavigateToSearchResult(selected[0]);
            }
        }
    }

    private void UpdateSelectionActionBar()
    {
        var count = DriveBrowserActive ? SelectedEntries().Count : 0;
        SelectionActionBar.Visibility = count > 0 ? Visibility.Visible : Visibility.Collapsed;
        SelectionSummaryLabel.Text = count == 1 ? "1 item selected" : $"{count} items selected";
    }

    private void SelectionDownload_Click(object sender, RoutedEventArgs e)
    {
        var file = SelectedEntries().FirstOrDefault(x => !x.IsFolder);
        if (file is not null) _ = DownloadEntryAsync(file);
    }

    private void SelectionMove_Click(object sender, RoutedEventArgs e)
    {
        var selected = SelectedEntries();
        if (selected.Count > 0) _ = ShowMoveOrCopyDialogAsync(selected, isCopy: false);
    }

    private void SelectionCopy_Click(object sender, RoutedEventArgs e)
    {
        var selected = SelectedEntries();
        if (selected.Count > 0) _ = ShowMoveOrCopyDialogAsync(selected, isCopy: true);
    }

    private void SelectionDelete_Click(object sender, RoutedEventArgs e)
    {
        var selected = SelectedEntries();
        if (selected.Count > 0) _ = ShowDeleteConfirmAsync(selected);
    }

    private void SelectionClear_Click(object sender, RoutedEventArgs e) => ClearEntrySelection();

    // ── Internal clipboard ────────────────────────────────────────────────

    private void CopySelectionToClipboard(bool cut)
    {
        var selected = SelectedEntries();
        if (selected.Count == 0) return;
        _clipboard = new EntryClipboardState
        {
            Ids = selected.Select(x => x.Id).ToList(),
            Cut = cut
        };
        PasteToolbarBtn.IsEnabled = true;
        RefreshCutAndPendingVisuals();
        ShowInfo("Clipboard", $"{selected.Count} item(s) {(cut ? "cut" : "copied")} — paste with Ctrl+V or the Paste command.", InfoBarSeverity.Informational);
    }

    private void PasteClipboardIntoCurrentTarget()
    {
        var selected = SelectedEntries();
        var dest = selected.Count == 1 && selected[0].IsFolder ? selected[0].Id : _cwd;
        PasteClipboard(dest);
    }

    private void PasteClipboard(string dest)
    {
        if (_clipboard is null) return;
        var cut = _clipboard.Cut;
        var pasted = new List<string>();
        foreach (var id in _clipboard.Ids)
        {
            if (!ObjectExists(id)) continue;
            if (cut && !CanDropInto(dest, [id])) continue;
            if (cut) _core.Move(id, dest);
            else _core.Copy(id, dest);
            pasted.Add(id);
        }
        if (pasted.Count > 0)
        {
            MarkPending(pasted, cut ? PendingOpKind.Move : PendingOpKind.Copy, dest);
        }
        if (cut) _clipboard = null;
        PasteToolbarBtn.IsEnabled = _clipboard is not null;
        RefreshCutAndPendingVisuals();
    }

    private void PasteToolbar_Click(object sender, RoutedEventArgs e) => PasteClipboard(_cwd);

    private void RefreshCutAndPendingVisuals()
    {
        PruneExpiredPendingOps();
        foreach (var entry in _visibleEntries)
        {
            entry.IsCut = _clipboard?.Cut == true && _clipboard.Ids.Contains(entry.Id);
            entry.IsPending = _pendingOps.ContainsKey(entry.Id);
        }
    }

    private bool ObjectExists(string id) =>
        (_foldersById.TryGetValue(id, out var folder) && !folder.Tombstoned) ||
        (_filesById.TryGetValue(id, out var file) && !file.Tombstoned);

    // ── Remote drag-and-drop ──────────────────────────────────────────────

    private void Entries_DragItemsStarting(object sender, DragItemsStartingEventArgs e)
    {
        var dragged = e.Items.OfType<DriveEntryViewModel>().Select(x => x.Id).ToList();
        if (dragged.Count == 0)
        {
            e.Cancel = true;
            return;
        }

        _remoteDragActive = true;
        _draggedEntryIds = dragged;
        e.Data.RequestedOperation = DataPackageOperation.Move;
        e.Data.SetText(InternalDragPrefix + string.Join('\n', dragged));
    }

    private void Entries_DragItemsCompleted(ListViewBase sender, DragItemsCompletedEventArgs args)
    {
        _remoteDragActive = false;
        _draggedEntryIds = [];
        foreach (var entry in _visibleEntries) entry.IsDropTarget = false;
    }

    private static DriveEntryViewModel? DropTargetVm(object sender) =>
        (sender as FrameworkElement)?.DataContext as DriveEntryViewModel;

    private void EntryDropTarget_DragEnter(object sender, DragEventArgs e)
    {
        var target = DropTargetVm(sender);
        if (target is not null && target.IsFolder && CanDropInto(target.Id, _draggedEntryIds))
        {
            target.IsDropTarget = true;
        }
    }

    private void EntryDropTarget_DragOver(object sender, DragEventArgs e)
    {
        var target = DropTargetVm(sender);
        var legal = _remoteDragActive && target is not null && target.IsFolder && CanDropInto(target.Id, _draggedEntryIds);
        if (!legal || target is null)
        {
            e.AcceptedOperation = DataPackageOperation.None;
            return;
        }

        var copy = IsCtrlDown();
        e.AcceptedOperation = copy ? DataPackageOperation.Copy : DataPackageOperation.Move;
        e.DragUIOverride.Caption = copy ? $"Copy into {target.Name}" : $"Move into {target.Name}";
        e.Handled = true;
    }

    private void EntryDropTarget_DragLeave(object sender, DragEventArgs e)
    {
        var target = DropTargetVm(sender);
        if (target is not null) target.IsDropTarget = false;
    }

    private async void EntryDropTarget_Drop(object sender, DragEventArgs e)
    {
        var target = DropTargetVm(sender);
        if (target is not null) target.IsDropTarget = false;
        if (target is null || !target.IsFolder || !_remoteDragActive) return;

        var ids = _draggedEntryIds.ToList();
        if (ids.Count == 0 && e.DataView.Contains(StandardDataFormats.Text))
        {
            var text = await e.DataView.GetTextAsync();
            if (text.StartsWith(InternalDragPrefix, StringComparison.Ordinal))
            {
                ids = text[InternalDragPrefix.Length..]
                    .Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries)
                    .ToList();
            }
        }

        var legalIds = ids.Where(id => CanDropInto(target.Id, [id])).ToList();
        if (legalIds.Count == 0)
        {
            e.Handled = true;
            return;
        }

        var copy = IsCtrlDown();
        foreach (var id in legalIds)
        {
            if (copy) _core.Copy(id, target.Id);
            else _core.Move(id, target.Id);
        }
        MarkPending(legalIds, copy ? PendingOpKind.Copy : PendingOpKind.Move, target.Id);
        e.Handled = true;
    }

    private bool IsSameOrDescendant(string ancestorFolderId, string candidateId)
    {
        if (ancestorFolderId == candidateId) return true;
        var cursor = candidateId;
        var guard = 0;
        while (!string.IsNullOrEmpty(cursor) && guard++ < 256 && _foldersById.TryGetValue(cursor, out var folder))
        {
            if (folder.Parent == ancestorFolderId) return true;
            cursor = folder.Parent;
        }
        return false;
    }

    private bool CanDropInto(string target, IReadOnlyList<string> ids)
    {
        if (!string.IsNullOrEmpty(target) && !_foldersById.TryGetValue(target, out var folder))
        {
            return false;
        }
        if (!string.IsNullOrEmpty(target) && _foldersById[target].Tombstoned) return false;
        if (ids.Count == 0) return false;

        foreach (var id in ids)
        {
            if (id == target) return false;
            if (_foldersById.ContainsKey(id) && IsSameOrDescendant(id, target)) return false;
        }
        return true;
    }

    private List<BreadcrumbSegment> LegalDestinationsFor(IReadOnlyList<DriveEntryViewModel> entries)
    {
        var ids = entries.Select(x => x.Id).ToList();
        var destinations = new List<BreadcrumbSegment>
        {
            new() { Id = string.Empty, Name = "/ (Drive root)" }
        };
        foreach (var folder in _foldersById.Values.Where(f => !f.Tombstoned).OrderBy(f => GetFolderPath(f.Id), StringComparer.OrdinalIgnoreCase))
        {
            if (CanDropInto(folder.Id, ids))
            {
                destinations.Add(new BreadcrumbSegment { Id = folder.Id, Name = GetFolderPath(folder.Id) });
            }
        }
        return destinations;
    }

    // ── Context menus ─────────────────────────────────────────────────────

    private void ShowEntryContextMenu(FrameworkElement anchor, Windows.Foundation.Point point, IReadOnlyList<DriveEntryViewModel> targets)
    {
        var primary = targets[0];
        var menu = new MenuFlyout();
        if (targets.Count == 1 && !primary.IsFolder)
        {
            AddMenuItem(menu, "Download...", () => _ = DownloadEntryAsync(primary));
            AddMenuItem(menu, "View", () => OpenViewer(primary.Id));
            AddMenuItem(menu, "Stream externally", () => QueueStreamRequest(primary.Id, StreamRequestPurpose.ExternalHandoff));
            menu.Items.Add(new MenuFlyoutSeparator());
        }

        if (targets.Count == 1)
        {
            AddMenuItem(menu, "Rename (F2)", () => _ = ShowRenameDialogAsync(primary));
            AddMenuItem(menu, "Properties", () => _ = ShowPropertiesDialogAsync(primary));
            if (primary.IsFolder)
            {
                AddMenuItem(menu, "Folder style and pin...", () => _ = ShowFolderStyleDialogAsync(primary));
            }
            menu.Items.Add(new MenuFlyoutSeparator());
        }

        AddMenuItem(menu, "Copy (Ctrl+C)", () => CopySelectionToClipboard(cut: false));
        AddMenuItem(menu, "Cut (Ctrl+X)", () => CopySelectionToClipboard(cut: true));
        if (_clipboard is not null)
        {
            AddMenuItem(menu, "Paste here", () =>
            {
                var dest = targets.Count == 1 && primary.IsFolder ? primary.Id : _cwd;
                PasteClipboard(dest);
            });
        }
        menu.Items.Add(new MenuFlyoutSeparator());

        AddMenuItem(menu, "Move to...", () => _ = ShowMoveOrCopyDialogAsync(targets, isCopy: false));
        AddMenuItem(menu, "Copy to...", () => _ = ShowMoveOrCopyDialogAsync(targets, isCopy: true));
        AddMenuItem(menu, "Move to new folder...", () => _ = ShowMoveToNewFolderDialogAsync(targets));
        menu.Items.Add(new MenuFlyoutSeparator());
        AddMenuItem(menu, targets.Count == 1 ? "Move to Trash" : $"Move {targets.Count} items to Trash", () => _ = ShowDeleteConfirmAsync(targets));
        menu.ShowAt(anchor, point);
    }

    private void ShowEmptySpaceContextMenu(FrameworkElement anchor, Windows.Foundation.Point point)
    {
        var menu = new MenuFlyout();
        AddMenuItem(menu, "Upload files...", () => _ = PickFilesForReviewAsync());
        AddMenuItem(menu, "Upload folder...", () => _ = PickFolderForReviewAsync());
        AddMenuItem(menu, "Import archive...", () => _ = PickArchiveForImportAsync());
        AddMenuItem(menu, "New folder...", () => NewFolder_Click(this, new RoutedEventArgs()));
        if (_clipboard is not null)
        {
            AddMenuItem(menu, "Paste", () => PasteClipboard(_cwd));
        }
        AddMenuItem(menu, "Refresh", () => _core.Sync());
        AddMenuItem(menu, "Select all", SelectAllEntries);
        menu.ShowAt(anchor, point);
    }

    private static void AddMenuItem(MenuFlyout menu, string text, Action action)
    {
        var item = new MenuFlyoutItem { Text = text };
        item.Click += (_, _) => action();
        menu.Items.Add(item);
    }

    // ── Sorting and searching ─────────────────────────────────────────────

    private void SortKeyMenuItem_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not MenuFlyoutItem item) return;
        _sortKey = (item.Tag as string) switch
        {
            "size" => EntrySortKey.Size,
            "date" => EntrySortKey.Date,
            _ => EntrySortKey.Name
        };
        UpdateSortChrome();
        RebuildVisibleEntries();
    }

    private void ToggleSortDirection_Click(object sender, RoutedEventArgs e)
    {
        _sortAscending = !_sortAscending;
        UpdateSortChrome();
        RebuildVisibleEntries();
    }

    private void UpdateSortChrome()
    {
        SortKeyBtn.Label = _sortKey switch
        {
            EntrySortKey.Size => "Sort: Size",
            EntrySortKey.Date => "Sort: Date",
            _ => "Sort: Name"
        };
        SortDirectionBtn.Label = _sortAscending ? "Ascending" : "Descending";
    }

    private string GetFolderPath(string folderId)
    {
        if (string.IsNullOrEmpty(folderId)) return "/";
        var parts = new List<string>();
        var cursor = folderId;
        var guard = 0;
        while (!string.IsNullOrEmpty(cursor) && guard++ < 128 && _foldersById.TryGetValue(cursor, out var folder))
        {
            parts.Add(folder.Name);
            cursor = folder.Parent;
        }
        parts.Reverse();
        return "/" + string.Join("/", parts);
    }

    private string GetEntryPath(DriveEntryViewModel entry)
    {
        var parent = GetFolderPath(entry.Parent);
        return parent == "/" ? parent + entry.Name : parent + "/" + entry.Name;
    }

    // ── Move to new folder / properties / pending operations ─────────────

    private async Task ShowMoveToNewFolderDialogAsync(IReadOnlyList<DriveEntryViewModel> entries)
    {
        if (entries.Count == 0) return;
        var box = new TextBox { Header = "New folder name", PlaceholderText = "New folder" };
        var dialog = new ContentDialog
        {
            Title = $"Move {entries.Count} item(s) to a new folder",
            Content = box,
            PrimaryButtonText = "Create and move",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary || string.IsNullOrWhiteSpace(box.Text)) return;

        var id = "d:" + Guid.NewGuid().ToString();
        var name = box.Text.Trim();
        _core.MkdirId(id, _cwd, name);
        var ids = entries.Select(x => x.Id).ToList();
        foreach (var obj in ids)
        {
            _core.Move(obj, id);
        }
        MarkPending(ids, PendingOpKind.Move, id);
        ClearEntrySelection();
    }

    private async Task ShowPropertiesDialogAsync(DriveEntryViewModel entry)
    {
        var rows = new List<(string Key, string Value)>
        {
            ("Type", entry.IsFolder ? "Folder" : entry.Encrypted ? "File (encrypted)" : "File"),
            ("Name", entry.Name),
            ("Location", GetEntryPath(entry)),
            ("Object id", entry.Id)
        };

        if (!entry.IsFolder)
        {
            rows.Insert(2, ("Plaintext size", $"{UnadoptedDto.FormatBytes(entry.LogicalSize)} ({entry.LogicalSize:N0} B)"));
            rows.Insert(3, ("Ciphertext size", $"{UnadoptedDto.FormatBytes(entry.StoredSize)} ({entry.StoredSize:N0} B)"));
            if (entry.UploadTime > 0)
            {
                rows.Add(("Uploaded", DateTimeOffset.FromUnixTimeSeconds(entry.UploadTime).ToLocalTime().ToString("yyyy-MM-dd HH:mm:ss")));
            }
            rows.Add(("Parts", entry.PartCount <= 1 ? "1" : entry.PartCount.ToString()));
        }
        else
        {
            var childFolders = _foldersById.Values.Count(f => !f.Tombstoned && f.Parent == entry.Id);
            var childFiles = _filesById.Values.Count(f => !f.Tombstoned && f.Parent == entry.Id);
            rows.Add(("Contents", $"{childFolders} folder(s), {childFiles} file(s)"));
        }

        var grid = new Grid { ColumnSpacing = 14, RowSpacing = 8, MinWidth = 420 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(118) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        for (var i = 0; i < rows.Count; i++)
        {
            grid.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            var key = new TextBlock
            {
                Text = rows[i].Key,
                Foreground = new Microsoft.UI.Xaml.Media.SolidColorBrush(Microsoft.UI.Colors.Gray),
                FontSize = 12,
                VerticalAlignment = VerticalAlignment.Center
            };
            var value = new TextBlock
            {
                Text = rows[i].Value,
                TextWrapping = TextWrapping.Wrap,
                IsTextSelectionEnabled = true,
                VerticalAlignment = VerticalAlignment.Center
            };
            Grid.SetRow(key, i);
            Grid.SetRow(value, i);
            Grid.SetColumn(value, 1);
            grid.Children.Add(key);
            grid.Children.Add(value);
        }

        var dialog = new ContentDialog
        {
            Title = "Properties",
            Content = grid,
            CloseButtonText = "Close",
            XamlRoot = Content.XamlRoot
        };
        await dialog.ShowAsync();
    }

    private void MarkPending(IEnumerable<string> ids, PendingOpKind kind, string dest = "", string expectedName = "")
    {
        var ttl = kind is PendingOpKind.Copy or PendingOpKind.Rename ? 8 : 15;
        var deadline = DateTimeOffset.Now.AddSeconds(ttl);
        foreach (var id in ids)
        {
            _pendingOps[id] = new PendingOpState
            {
                Kind = kind,
                Dest = dest,
                ExpectedName = expectedName,
                Deadline = deadline
            };
        }
        RefreshCutAndPendingVisuals();
    }

    private void PruneExpiredPendingOps()
    {
        var now = DateTimeOffset.Now;
        foreach (var expired in _pendingOps.Where(p => p.Value.Deadline < now).Select(p => p.Key).ToList())
        {
            var op = _pendingOps[expired];
            _pendingOps.Remove(expired);
            LogPendingOpExpired(expired, op);
        }
    }

    private void ReconcilePendingOpsAfterNamespace()
    {
        foreach (var pair in _pendingOps.ToList())
        {
            var id = pair.Key;
            var op = pair.Value;
            string? parent = null;
            string? name = null;
            var tombstoned = false;
            if (_foldersById.TryGetValue(id, out var folder))
            {
                parent = folder.Parent;
                name = folder.Name;
                tombstoned = folder.Tombstoned;
            }
            else if (_filesById.TryGetValue(id, out var file))
            {
                parent = file.Parent;
                name = file.Name;
                tombstoned = file.Tombstoned;
            }

            var clear = op.Kind switch
            {
                PendingOpKind.Move => parent == op.Dest,
                PendingOpKind.Delete => parent is null || tombstoned,
                PendingOpKind.Rename => name == op.ExpectedName,
                PendingOpKind.Copy => true,
                _ => false
            };
            if (clear)
            {
                _pendingOps.Remove(id);
                LogPendingOpCompleted(id, op);
            }
        }
        PruneExpiredPendingOps();
    }
}
