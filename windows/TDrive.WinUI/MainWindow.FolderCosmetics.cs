using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private static readonly string[] FolderColorNames =
    [
        "Default", "Slate", "Red", "Orange", "Yellow", "Green", "Teal", "Blue", "Purple"
    ];

    private static readonly string[] FolderBadgeNames =
    [
        "No badge", "Star", "Heart", "Music", "Code", "Book"
    ];

    private string FolderStylesPath()
    {
        var root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "tdrive");
        var account = string.IsNullOrWhiteSpace(_activeAccountId) ? "default" : _activeAccountId!;
        foreach (var ch in Path.GetInvalidFileNameChars()) account = account.Replace(ch, '_');
        return Path.Combine(root, "accounts", account, "folder_styles.json");
    }

    private void LoadFolderStyles()
    {
        _folderStyles = [];
        var path = FolderStylesPath();
        try
        {
            if (!File.Exists(path) && string.IsNullOrWhiteSpace(_activeAccountId))
            {
                var legacy = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "tdrive", "folder_styles.json");
                if (File.Exists(legacy)) path = legacy;
            }
            if (File.Exists(path))
            {
                var loaded = JsonSerializer.Deserialize<Dictionary<string, FolderStyleDto>>(File.ReadAllText(path));
                if (loaded is not null) _folderStyles = loaded;
            }
        }
        catch
        {
            _folderStyles = [];
        }
        RebuildFavoriteChips();
    }

    private void SaveFolderStyles()
    {
        try
        {
            foreach (var key in _folderStyles.Where(p => p.Value.IsDefault).Select(p => p.Key).ToList())
            {
                _folderStyles.Remove(key);
            }
            var path = FolderStylesPath();
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            File.WriteAllText(path, JsonSerializer.Serialize(_folderStyles, new JsonSerializerOptions { WriteIndented = true }));
        }
        catch (Exception ex)
        {
            ShowInfo("Could not save folder styles", ex.Message, InfoBarSeverity.Warning);
        }
    }

    private FolderStyleDto StyleForFolder(string id) =>
        _folderStyles.TryGetValue(id, out var style) ? style : new FolderStyleDto();

    private void ApplyFolderCosmetics(DriveEntryViewModel vm)
    {
        if (!vm.IsFolder) return;
        var style = StyleForFolder(vm.Id);
        vm.FolderColor = Math.Clamp(style.Color, 0, 8);
        vm.FolderBadge = Math.Clamp(style.Badge, 0, 5);
        vm.IsFavorite = style.Fav;
    }

    private async Task ShowFolderStyleDialogAsync(DriveEntryViewModel folder)
    {
        if (!folder.IsFolder) return;
        var current = StyleForFolder(folder.Id);
        var color = new ComboBox { Header = "Folder color", HorizontalAlignment = HorizontalAlignment.Stretch };
        foreach (var name in FolderColorNames) color.Items.Add(new ComboBoxItem { Content = name });
        color.SelectedIndex = Math.Clamp(current.Color, 0, FolderColorNames.Length - 1);

        var badge = new ComboBox { Header = "Badge glyph", HorizontalAlignment = HorizontalAlignment.Stretch };
        foreach (var name in FolderBadgeNames) badge.Items.Add(new ComboBoxItem { Content = name });
        badge.SelectedIndex = Math.Clamp(current.Badge, 0, FolderBadgeNames.Length - 1);

        var pin = new ToggleSwitch
        {
            Header = "Pin to breadcrumb bar",
            OnContent = "Pinned",
            OffContent = "Not pinned",
            IsOn = current.Fav
        };

        var stack = new StackPanel { Spacing = 12, MinWidth = 360 };
        stack.Children.Add(new TextBlock
        {
            Text = "Cosmetics are stored locally on this machine; they are never written to Telegram metadata.",
            TextWrapping = TextWrapping.Wrap
        });
        stack.Children.Add(color);
        stack.Children.Add(badge);
        stack.Children.Add(pin);

        var dialog = new ContentDialog
        {
            Title = $"Folder style — {folder.Name}",
            Content = stack,
            PrimaryButtonText = "Save",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;

        var style = new FolderStyleDto
        {
            Color = Math.Max(0, color.SelectedIndex),
            Badge = Math.Max(0, badge.SelectedIndex),
            Fav = pin.IsOn
        };
        if (style.IsDefault) _folderStyles.Remove(folder.Id);
        else _folderStyles[folder.Id] = style;
        SaveFolderStyles();
        RebuildFavoriteChips();
        RebuildVisibleEntries();
    }

    private void RebuildFavoriteChips()
    {
        _favoriteChipItems.Clear();
        if (_foldersById.Count == 0)
        {
            FavoriteChips.Visibility = Visibility.Collapsed;
            return;
        }

        var favorites = _folderStyles
            .Where(p => p.Value.Fav && _foldersById.TryGetValue(p.Key, out var f) && !f.Tombstoned)
            .OrderBy(p => GetFolderPath(p.Key), StringComparer.OrdinalIgnoreCase)
            .ToList();
        foreach (var fav in favorites)
        {
            _favoriteChipItems.Add(new BreadcrumbSegment
            {
                Id = fav.Key,
                Name = _foldersById[fav.Key].Name
            });
        }
        FavoriteChips.Visibility = _favoriteChipItems.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void FavoriteChip_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id })
        {
            NavigateToFolder(id);
        }
    }
}
