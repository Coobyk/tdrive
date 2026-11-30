using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;

namespace TDrive.WinUI;

public sealed partial class SharingManagerView : UserControl
{
    private readonly ObservableCollection<JoinRequestDto> _requests = [];
    private NativeCore? _core;
    private ChannelDto? _channel;
    private bool _leaveConfirmArmed;

    public event EventHandler? CloseRequested;
    public event EventHandler<long>? LeaveRequested;

    public SharingManagerView()
    {
        InitializeComponent();
        JoinRequestsList.ItemsSource = _requests;
        UpdateEmptyState();
    }

    public void Attach(NativeCore core, ChannelDto channel)
    {
        _core = core;
        _channel = channel;
        SharingStatusText.Text = $"Managing sharing for {channel.Title}.";
        RefreshAll();
    }

    public void SetInviteLink(string link)
    {
        InviteLinkBox.Text = link;
        SharingStatusText.Text = "Invite link loaded.";
    }

    public void SetJoinRequests(IEnumerable<JoinRequestDto> requests)
    {
        _requests.Clear();
        foreach (var request in requests.OrderByDescending(r => r.RequestedAt))
        {
            _requests.Add(request);
        }
        UpdateEmptyState();
    }

    public void SetActionResult(bool success, string message)
    {
        SharingStatusText.Text = message;
        if (success)
        {
            _core?.ListJoinRequests();
        }
    }

    private void UpdateEmptyState()
    {
        NoRequestsPanel.Visibility = _requests.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void RefreshAll()
    {
        if (_core is null) return;
        SharingStatusText.Text = "Loading invite and join requests...";
        _core.ExportInvite(RequireApprovalToggle.IsOn);
        _core.ListJoinRequests();
    }

    private void Refresh_Click(object sender, RoutedEventArgs e) => RefreshAll();

    private void ReloadInvite_Click(object sender, RoutedEventArgs e)
    {
        if (_core is null) return;
        SharingStatusText.Text = "Reloading invite link...";
        _core.ExportInvite(RequireApprovalToggle.IsOn);
    }

    private void CopyInvite_Click(object sender, RoutedEventArgs e)
    {
        if (string.IsNullOrWhiteSpace(InviteLinkBox.Text)) return;
        var package = new DataPackage();
        package.SetText(InviteLinkBox.Text);
        Clipboard.SetContent(package);
        SharingStatusText.Text = "Invite link copied.";
    }

    private void ApproveRequest_Click(object sender, RoutedEventArgs e) => AnswerRequest(sender, approve: true);

    private void DenyRequest_Click(object sender, RoutedEventArgs e) => AnswerRequest(sender, approve: false);

    private void AnswerRequest(object sender, bool approve)
    {
        if (_core is null || (sender as FrameworkElement)?.DataContext is not JoinRequestDto request) return;
        SharingStatusText.Text = approve ? $"Approving {request.Title}..." : $"Denying {request.Title}...";
        _core.HideJoinRequest(request.UserId, request.AccessHash, approve);
    }

    private void LeaveDrive_Click(object sender, RoutedEventArgs e)
    {
        if (_core is null || _channel is null) return;
        if (!_leaveConfirmArmed)
        {
            _leaveConfirmArmed = true;
            LeaveDriveButton.Content = "Click again to confirm";
            SharingStatusText.Text = "Leaving removes this shared drive from your Telegram account.";
            return;
        }

        SharingStatusText.Text = "Leaving shared drive...";
        LeaveRequested?.Invoke(this, _channel.Id);
        _core.LeaveChannel(_channel.Id, _channel.AccessHash);
        CloseRequested?.Invoke(this, EventArgs.Empty);
    }
}
