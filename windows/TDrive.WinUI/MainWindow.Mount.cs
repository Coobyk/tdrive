using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private string? _mountedDir;
    private bool _mountOperationInProgress;

    private async void MountDrive_Click(object sender, RoutedEventArgs e)
    {
        if (_mountedDir is not null)
        {
            RequestUnmount();
            return;
        }
        await ShowMountDialogAsync();
    }

    private void UnmountDrive_Click(object sender, RoutedEventArgs e) => RequestUnmount();

    private void RequestUnmount()
    {
        if (_mountedDir is null || _mountOperationInProgress) return;
        _mountOperationInProgress = true;
        UpdateMountChrome();
        _core.Unmount();
    }

    private async Task ShowMountDialogAsync()
    {
        if (_currentChannel is null)
        {
            ShowInfo("No drive open", "Open a drive before mounting it as a Windows drive letter.", InfoBarSeverity.Warning);
            return;
        }

        var letterPicker = new ComboBox
        {
            Header = "Drive letter",
            HorizontalAlignment = HorizontalAlignment.Stretch
        };
        var selectedIndex = 0;
        var index = 0;
        for (var letter = 'D'; letter <= 'Z'; letter++)
        {
            var value = $"{letter}:";
            letterPicker.Items.Add(value);
            if (letter == 'T') selectedIndex = index;
            index++;
        }
        letterPicker.SelectedIndex = selectedIndex;

        var stack = new StackPanel { Spacing = 10, MinWidth = 430 };
        stack.Children.Add(new TextBlock
        {
            Text = "Mount the open TDrive as a Windows network drive over the local WebDAV endpoint. If the selected letter is occupied, Windows may use the next free letter.",
            TextWrapping = TextWrapping.Wrap
        });
        stack.Children.Add(letterPicker);
        stack.Children.Add(new TextBlock
        {
            Text = "Keep TDrive running while the drive is mounted. The mount is per-user, non-persistent, and becomes unavailable when TDrive exits or you sign out.",
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap
        });
        stack.Children.Add(new TextBlock
        {
            Text = "Windows WebDAV copies files larger than 50 MB only after increasing the operating system's WebClient FileSizeLimitInBytes setting.",
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap
        });

        var dialog = new ContentDialog
        {
            Title = "Mount drive",
            Content = stack,
            PrimaryButtonText = "Mount",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;

        var target = letterPicker.SelectedItem as string ?? "T:";
        _mountOperationInProgress = true;
        UpdateMountChrome();
        _core.Mount(target);
    }

    private void ApplyMountState(JsonElement root)
    {
        string? dir = null;
        if (root.TryGetProperty("dir", out var dirProp) && dirProp.ValueKind == JsonValueKind.String)
        {
            dir = dirProp.GetString();
        }
        string? error = null;
        if (root.TryGetProperty("error", out var errorProp) && errorProp.ValueKind == JsonValueKind.String)
        {
            error = errorProp.GetString();
        }

        _mountOperationInProgress = false;
        _mountedDir = string.IsNullOrWhiteSpace(dir) ? null : dir;
        UpdateMountChrome();

        if (!string.IsNullOrWhiteSpace(error))
        {
            ShowInfo("Drive mount error", error, InfoBarSeverity.Error);
        }
        else if (_mountedDir is not null)
        {
            ShowInfo("Drive mounted", $"The open drive is available at {_mountedDir}. Keep TDrive running while you use it.", InfoBarSeverity.Success);
        }
    }

    private void UpdateMountChrome()
    {
        var mounted = _mountedDir is not null;
        MountStatusChip.Visibility = mounted ? Visibility.Visible : Visibility.Collapsed;
        MountStatusText.Text = mounted ? $"Mounted at {_mountedDir}" : string.Empty;
        MountDriveActionBtn.Label = mounted
            ? "Unmount drive"
            : _mountOperationInProgress ? "Working..." : "Mount drive";
        MountDriveActionBtn.IsEnabled = !_mountOperationInProgress;
    }
}
