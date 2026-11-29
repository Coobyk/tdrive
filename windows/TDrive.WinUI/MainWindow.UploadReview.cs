using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private async Task PickFilesForReviewAsync()
    {
        if (_currentChannel is null) return;
        var picker = new FileOpenPicker();
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        picker.FileTypeFilter.Add("*");
        var picked = await picker.PickMultipleFilesAsync();
        if (picked is null || picked.Count == 0) return;
        await ShowUploadReviewAsync(picked.Select(f => f.Path));
    }

    private async Task PickFolderForReviewAsync()
    {
        if (_currentChannel is null) return;
        var picker = new FolderPicker();
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        picker.FileTypeFilter.Add("*");
        var folder = await picker.PickSingleFolderAsync();
        if (folder is null) return;
        await ShowUploadReviewAsync([folder.Path]);
    }

    private static string NormalizePickPath(string path) =>
        Path.GetFullPath(path).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);

    private static bool PathContains(string parent, string child)
    {
        var p = NormalizePickPath(parent);
        var c = NormalizePickPath(child);
        if (string.Equals(p, c, StringComparison.OrdinalIgnoreCase)) return true;
        return c.StartsWith(p + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase);
    }

    private static UploadPick? MakeUploadPick(string path)
    {
        try
        {
            var full = NormalizePickPath(path);
            if (File.Exists(full))
            {
                var info = new FileInfo(full);
                return new UploadPick
                {
                    Path = full,
                    Name = info.Name,
                    IsDirectory = false,
                    FileCount = 1,
                    Bytes = info.Length
                };
            }
            if (!Directory.Exists(full)) return null;

            long count = 0;
            long bytes = 0;
            foreach (var file in Directory.EnumerateFiles(full, "*", new EnumerationOptions
            {
                RecurseSubdirectories = true,
                IgnoreInaccessible = true,
                AttributesToSkip = System.IO.FileAttributes.ReparsePoint
            }))
            {
                count++;
                try { bytes += new FileInfo(file).Length; } catch { }
            }
            return new UploadPick
            {
                Path = full,
                Name = new DirectoryInfo(full).Name,
                IsDirectory = true,
                FileCount = count,
                Bytes = bytes
            };
        }
        catch
        {
            return null;
        }
    }

    private static void MergeUploadPick(ObservableCollection<UploadPick> picks, string path)
    {
        var pick = MakeUploadPick(path);
        if (pick is null) return;
        if (picks.Any(existing => PathContains(existing.Path, pick.Path)))
        {
            return;
        }
        if (pick.IsDirectory)
        {
            for (var i = picks.Count - 1; i >= 0; i--)
            {
                if (PathContains(pick.Path, picks[i].Path)) picks.RemoveAt(i);
            }
        }
        picks.Add(pick);
    }

    private async Task ShowUploadReviewAsync(IEnumerable<string> initialPaths)
    {
        if (_currentChannel is null) return;
        var picks = new ObservableCollection<UploadPick>();
        foreach (var path in initialPaths.Where(p => !string.IsNullOrWhiteSpace(p)))
        {
            MergeUploadPick(picks, path);
        }

        var list = new ListView
        {
            ItemsSource = picks,
            SelectionMode = ListViewSelectionMode.Extended,
            Height = 190,
            HorizontalAlignment = HorizontalAlignment.Stretch
        };
        var summary = new TextBlock
        {
            Foreground = new Microsoft.UI.Xaml.Media.SolidColorBrush(Microsoft.UI.Colors.Gray),
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap
        };
        var modeCombo = new ComboBox { HorizontalAlignment = HorizontalAlignment.Stretch, SelectedIndex = 0 };
        modeCombo.Items.Add(new ComboBoxItem { Content = "Just upload — items land here as-is", Tag = UploadPlanMode.JustUpload });
        modeCombo.Items.Add(new ComboBoxItem { Content = "New folder — wrap everything in one folder", Tag = UploadPlanMode.NewFolder });
        modeCombo.Items.Add(new ComboBoxItem { Content = "7z archive — upload one compressed archive", Tag = UploadPlanMode.Archive });

        var defaultName = picks.Count == 1 ? picks[0].Name : "upload";
        var nameBox = new TextBox
        {
            Header = "Folder or archive name",
            Text = defaultName,
            Visibility = Visibility.Collapsed
        };
        var passwordBox = new PasswordBox
        {
            Header = "Archive password (optional)",
            Visibility = Visibility.Collapsed
        };
        var encryptionHint = new TextBlock
        {
            Text = "Vault unlocked — these uploads will be encrypted with your vault passphrase.",
            Foreground = new Microsoft.UI.Xaml.Media.SolidColorBrush(Microsoft.UI.Colors.CornflowerBlue),
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap,
            Visibility = _vaultUnlocked ? Visibility.Visible : Visibility.Collapsed
        };

        var dialog = new ContentDialog
        {
            Title = "Review upload",
            PrimaryButtonText = "Upload",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };

        void UpdateSummary()
        {
            var files = picks.Sum(p => p.FileCount);
            var bytes = picks.Sum(p => p.Bytes);
            summary.Text = picks.Count == 0
                ? "No items selected. Add files or folders to begin."
                : $"{picks.Count} item(s), {files} file(s), {UnadoptedDto.FormatBytes(bytes)} total";
            dialog.IsPrimaryButtonEnabled = picks.Count > 0;
        }

        void UpdateModeInputs()
        {
            var mode = (modeCombo.SelectedItem as ComboBoxItem)?.Tag as UploadPlanMode? ?? UploadPlanMode.JustUpload;
            nameBox.Visibility = mode == UploadPlanMode.JustUpload ? Visibility.Collapsed : Visibility.Visible;
            nameBox.Header = mode == UploadPlanMode.Archive ? "Archive name (.7z)" : "New folder name";
            passwordBox.Visibility = mode == UploadPlanMode.Archive ? Visibility.Visible : Visibility.Collapsed;
        }

        var addFiles = new Button { Content = "Add files..." };
        var addFolder = new Button { Content = "Add folder..." };
        var remove = new Button { Content = "Remove selected" };
        addFiles.Click += async (_, _) =>
        {
            var picker = new FileOpenPicker();
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
            picker.FileTypeFilter.Add("*");
            var more = await picker.PickMultipleFilesAsync();
            if (more is not null)
            {
                foreach (var file in more) MergeUploadPick(picks, file.Path);
                UpdateSummary();
            }
        };
        addFolder.Click += async (_, _) =>
        {
            var picker = new FolderPicker();
            InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
            picker.FileTypeFilter.Add("*");
            var folder = await picker.PickSingleFolderAsync();
            if (folder is not null)
            {
                MergeUploadPick(picks, folder.Path);
                UpdateSummary();
            }
        };
        remove.Click += (_, _) =>
        {
            foreach (var item in list.SelectedItems.OfType<UploadPick>().ToList()) picks.Remove(item);
            UpdateSummary();
        };
        modeCombo.SelectionChanged += (_, _) => UpdateModeInputs();

        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        buttons.Children.Add(addFiles);
        buttons.Children.Add(addFolder);
        buttons.Children.Add(remove);

        var stack = new StackPanel { Spacing = 10, MinWidth = 540 };
        stack.Children.Add(summary);
        stack.Children.Add(list);
        stack.Children.Add(buttons);
        stack.Children.Add(encryptionHint);
        stack.Children.Add(new TextBlock { Text = "Upload mode", FontSize = 12 });
        stack.Children.Add(modeCombo);
        stack.Children.Add(nameBox);
        stack.Children.Add(passwordBox);
        dialog.Content = stack;
        UpdateSummary();
        UpdateModeInputs();

        if (await dialog.ShowAsync() != ContentDialogResult.Primary || picks.Count == 0) return;

        var selectedMode = (modeCombo.SelectedItem as ComboBoxItem)?.Tag as UploadPlanMode? ?? UploadPlanMode.JustUpload;
        var paths = picks.Select(p => p.Path).ToList();
        var name = string.IsNullOrWhiteSpace(nameBox.Text) ? "upload" : nameBox.Text.Trim();
        _expectedUploads = selectedMode == UploadPlanMode.Archive ? 1 : (int)Math.Min(int.MaxValue, picks.Sum(p => p.FileCount));
        _uploadsDone = 0;
        _countedDoneUploads.Clear();
        switch (selectedMode)
        {
            case UploadPlanMode.NewFolder:
                _core.UploadItems(paths, _cwd, name);
                break;
            case UploadPlanMode.Archive:
                var password = string.IsNullOrWhiteSpace(passwordBox.Password) ? null : passwordBox.Password;
                _core.UploadArchive(paths, name, _cwd, password);
                break;
            default:
                _core.UploadItems(paths, _cwd);
                break;
        }
        UpdateTransfersHeader();
    }
}
