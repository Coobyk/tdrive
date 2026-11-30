using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.System;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private bool _pathEditMode;

    private void EnterPathEditMode()
    {
        if (!DriveBrowserActive || _pathEditMode) return;
        _pathEditMode = true;
        PathEditBox.Text = GetFolderPath(_cwd);
        PathBreadcrumbs.Visibility = Microsoft.UI.Xaml.Visibility.Collapsed;
        PathEditBox.Visibility = Microsoft.UI.Xaml.Visibility.Visible;
        PathEditBox.Focus(Microsoft.UI.Xaml.FocusState.Programmatic);
    }

    private void ExitPathEditMode()
    {
        _pathEditMode = false;
        PathEditBox.Visibility = Microsoft.UI.Xaml.Visibility.Collapsed;
        PathBreadcrumbs.Visibility = Microsoft.UI.Xaml.Visibility.Visible;
    }

    private IEnumerable<(string Path, string Id)> FolderPathIndex()
    {
        yield return ("/", string.Empty);
        foreach (var folder in _foldersById.Values.Where(f => !f.Tombstoned))
        {
            yield return (GetFolderPath(folder.Id), folder.Id);
        }
    }

    private string? ResolveFolderPath(string text)
    {
        var path = text.Trim().Replace('\\', '/');
        while (path.Length > 1 && path.EndsWith('/')) path = path[..^1];
        if (path.Length == 0 || path == "/") return string.Empty;
        if (!path.StartsWith('/')) path = "/" + path;

        foreach (var (candidate, id) in FolderPathIndex())
        {
            if (string.Equals(candidate, path, StringComparison.OrdinalIgnoreCase)) return id;
        }
        return null;
    }

    private bool NavigateToEditedPath(string text)
    {
        var id = ResolveFolderPath(text);
        if (id is null)
        {
            ShowInfo("Path not found", "No remote folder exactly matches that path.", InfoBarSeverity.Warning);
            return false;
        }

        NavigateToFolder(id);
        ExitPathEditMode();
        return true;
    }

    private void PathEditBox_TextChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        if (!_pathEditMode) return;
        var text = sender.Text.Trim().Replace('\\', '/');
        var paths = FolderPathIndex()
            .Select(p => p.Path)
            .Distinct(StringComparer.OrdinalIgnoreCase)
            .OrderBy(p => p, StringComparer.OrdinalIgnoreCase)
            .ToList();
        var prefix = paths.Where(p => p.StartsWith(text, StringComparison.OrdinalIgnoreCase)).Take(8).ToList();
        if (prefix.Count < 8 && text.Length > 0)
        {
            prefix.AddRange(paths.Where(p => !prefix.Contains(p, StringComparer.OrdinalIgnoreCase) && p.Contains(text, StringComparison.OrdinalIgnoreCase)).Take(8 - prefix.Count));
        }
        sender.ItemsSource = prefix;
    }

    private void PathEditBox_QuerySubmitted(AutoSuggestBox sender, AutoSuggestBoxQuerySubmittedEventArgs args)
    {
        var text = args.ChosenSuggestion as string ?? args.QueryText;
        NavigateToEditedPath(text);
    }

    private void PathEditBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Escape)
        {
            ExitPathEditMode();
            e.Handled = true;
        }
        else if (e.Key == VirtualKey.Enter)
        {
            if (sender is AutoSuggestBox box)
            {
                NavigateToEditedPath(box.Text);
                e.Handled = true;
            }
        }
    }
}
