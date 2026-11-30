using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private SharingManagerView? _activeSharingView;
    private long? _pendingLeaveChannelId;

    private async void ManageSharing_Click(object sender, RoutedEventArgs e)
    {
        if ((sender as FrameworkElement)?.DataContext is ChannelDto channel)
        {
            await ShowSharingManagerAsync(channel);
        }
    }

    private async Task ShowSharingManagerAsync(ChannelDto channel)
    {
        if (channel.IsPersonal)
        {
            ShowInfo("Personal drive", "Sharing controls are available on shared drives.", InfoBarSeverity.Informational);
            return;
        }

        if (_currentChannel?.Id != channel.Id)
        {
            OpenChannel(channel);
        }

        var view = new SharingManagerView();
        var dialog = new ContentDialog
        {
            Title = $"Sharing — {channel.Title}",
            Content = view,
            CloseButtonText = "Close",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = Content.XamlRoot
        };
        view.CloseRequested += (_, _) => dialog.Hide();
        view.LeaveRequested += (_, channelId) => _pendingLeaveChannelId = channelId;

        _activeSharingView = view;
        view.Attach(_core, channel);
        try
        {
            await dialog.ShowAsync();
        }
        finally
        {
            if (ReferenceEquals(_activeSharingView, view))
            {
                _activeSharingView = null;
            }
        }
    }

    private void HandleJoinRequestsEvent(JsonElement root)
    {
        if (!root.TryGetProperty("requests", out var requestsEl)) return;
        var requests = JsonSerializer.Deserialize<List<JoinRequestDto>>(requestsEl.GetRawText()) ?? [];
        _activeSharingView?.SetJoinRequests(requests);
    }

    private void HandleShareActionResultEvent(JsonElement root)
    {
        var action = root.TryGetProperty("action", out var a) ? a.GetString() ?? string.Empty : string.Empty;
        var success = root.TryGetProperty("success", out var s) && s.GetBoolean();
        var message = root.TryGetProperty("message", out var m) ? m.GetString() ?? string.Empty : string.Empty;

        _activeSharingView?.SetActionResult(success, message);
        if (!success)
        {
            ShowInfo("Sharing action failed", message, InfoBarSeverity.Error);
            return;
        }

        if (action == "leave_drive")
        {
            ShowInfo("Shared drive", string.IsNullOrWhiteSpace(message) ? "Left shared drive." : message, InfoBarSeverity.Success);
            if (_currentChannel is not null && _currentChannel.Id == _pendingLeaveChannelId)
            {
                _currentChannel = null;
                _cwd = string.Empty;
                TitleSubtitle.Text = string.Empty;
                ShowMainShell("drives");
            }
            _pendingLeaveChannelId = null;
            _core.ListChannels();
        }
    }
}
