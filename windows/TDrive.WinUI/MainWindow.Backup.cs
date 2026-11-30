using System.Collections.ObjectModel;
using System.Text.Json;
using System.Text.Json.Serialization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace TDrive.WinUI;

public sealed class BackupSourceDto
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("kind")]
    public string Kind { get; set; } = string.Empty;

    [JsonPropertyName("root")]
    public string Root { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("enabled")]
    public bool Enabled { get; set; }

    [JsonPropertyName("scan_complete")]
    public bool ScanComplete { get; set; }

    public string EnabledText => Enabled ? "Enabled" : "Disabled";
    public string ScanText => ScanComplete ? "Initial scan complete" : "Scanning for photos and videos...";
}

public sealed class BackupJobDto
{
    [JsonPropertyName("key")]
    public string Key { get; set; } = string.Empty;

    [JsonPropertyName("source_id")]
    public string SourceId { get; set; } = string.Empty;

    [JsonPropertyName("asset_id")]
    public string AssetId { get; set; } = string.Empty;

    [JsonPropertyName("path")]
    public string Path { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("media_type")]
    public string MediaType { get; set; } = string.Empty;

    [JsonPropertyName("rel_dir")]
    public string RelDir { get; set; } = string.Empty;

    [JsonPropertyName("size")]
    public long Size { get; set; }

    [JsonPropertyName("status")]
    public string Status { get; set; } = string.Empty;

    [JsonPropertyName("attempts")]
    public int Attempts { get; set; }

    [JsonPropertyName("next_attempt_at")]
    public long NextAttemptAt { get; set; }

    [JsonPropertyName("last_error")]
    public string LastError { get; set; } = string.Empty;

    [JsonPropertyName("remote_message_id")]
    public long RemoteMessageId { get; set; }

    public string SizeText => UnadoptedDto.FormatBytes(Size);
    public string StatusLabel => Status switch
    {
        "pending" => "Pending",
        "uploading" => "Uploading",
        "complete" => "Complete",
        "error" => "Error",
        "paused" => "Paused",
        "missing" => "Missing",
        _ => Status
    };

    public string DetailText
    {
        get
        {
            var parts = new List<string>();
            if (!string.IsNullOrWhiteSpace(MediaType)) parts.Add(MediaType);
            if (!string.IsNullOrWhiteSpace(RelDir)) parts.Add(RelDir);
            if (Attempts > 0) parts.Add($"{Attempts:N0} attempt(s)");
            if (NextAttemptAt > 0)
            {
                var when = DateTimeOffset.FromUnixTimeSeconds(NextAttemptAt).ToLocalTime();
                if (when > DateTimeOffset.Now) parts.Add($"next retry {when:HH:mm:ss}");
            }
            if (!string.IsNullOrWhiteSpace(LastError)) parts.Add(LastError);
            return string.Join(" · ", parts);
        }
    }

    public Visibility RetryVisibility => Status is "error" or "missing" or "paused" ? Visibility.Visible : Visibility.Collapsed;
}

public sealed class BackupStatusDto
{
    [JsonPropertyName("drive_id")]
    public long DriveId { get; set; }

    [JsonPropertyName("enabled")]
    public bool Enabled { get; set; }

    [JsonPropertyName("photos")]
    public bool Photos { get; set; }

    [JsonPropertyName("videos")]
    public bool Videos { get; set; }

    [JsonPropertyName("manual_paused")]
    public bool ManualPaused { get; set; }

    [JsonPropertyName("pending")]
    public long Pending { get; set; }

    [JsonPropertyName("uploading")]
    public long Uploading { get; set; }

    [JsonPropertyName("complete")]
    public long Complete { get; set; }

    [JsonPropertyName("error")]
    public long Error { get; set; }

    [JsonPropertyName("paused")]
    public long Paused { get; set; }

    [JsonPropertyName("missing")]
    public long Missing { get; set; }

    [JsonPropertyName("last_error")]
    public string LastError { get; set; } = string.Empty;

    [JsonPropertyName("blocked_reason")]
    public string? BlockedReason { get; set; }

    [JsonPropertyName("device_name")]
    public string DeviceName { get; set; } = string.Empty;

    [JsonPropertyName("destination_parent_id")]
    public string DestinationParentId { get; set; } = string.Empty;

    [JsonPropertyName("sources")]
    public List<BackupSourceDto> Sources { get; set; } = [];

    [JsonPropertyName("jobs")]
    public List<BackupJobDto> Jobs { get; set; } = [];
}

public sealed partial class MainWindow
{
    private readonly ObservableCollection<BackupSourceDto> _backupSources = [];
    private readonly ObservableCollection<BackupJobDto> _backupJobs = [];
    private BackupStatusDto? _backupStatus;
    private bool _backupUiInitialized;
    private bool _backupControlsUpdating;

    private void EnsureBackupUi()
    {
        if (_backupUiInitialized) return;
        BackupSourcesList.ItemsSource = _backupSources;
        BackupJobsList.ItemsSource = _backupJobs;
        _backupUiInitialized = true;
    }

    private void ApplyBackupStatus(JsonElement root)
    {
        if (!root.TryGetProperty("report", out var reportProp)) return;
        var report = JsonSerializer.Deserialize<BackupStatusDto>(reportProp.GetRawText());
        if (report is null) return;
        EnsureBackupUi();
        _backupStatus = report;

        _backupSources.Clear();
        foreach (var source in report.Sources) _backupSources.Add(source);
        _backupJobs.Clear();
        foreach (var job in report.Jobs) _backupJobs.Add(job);

        _backupControlsUpdating = true;
        try
        {
            BackupEnabledToggle.IsOn = report.Enabled;
            BackupPhotosToggle.IsOn = report.Photos;
            BackupVideosToggle.IsOn = report.Videos;
        }
        finally
        {
            _backupControlsUpdating = false;
        }

        BackupPendingCount.Text = report.Pending.ToString("N0");
        BackupUploadingCount.Text = report.Uploading.ToString("N0");
        BackupCompleteCount.Text = report.Complete.ToString("N0");
        BackupErrorCount.Text = report.Error.ToString("N0");
        BackupPausedCount.Text = report.Paused.ToString("N0");
        BackupMissingCount.Text = report.Missing.ToString("N0");

        var device = string.IsNullOrWhiteSpace(report.DeviceName) ? "this device" : report.DeviceName;
        BackupSubtitleText.Text = $"Encrypted backup from {device} into the open personal drive.";
        BackupLayoutText.Text = $"Layout: Photo backup/{device}/<source>/... — backups are encrypted-only and never fall back to plaintext uploads.";
        BackupStateText.Text = report.BlockedReason is not null
            ? "Blocked"
            : report.ManualPaused ? "Paused" : report.Enabled ? "Enabled" : "Disabled";
        BackupPauseBtn.IsEnabled = !report.ManualPaused;
        BackupResumeBtn.IsEnabled = report.ManualPaused;

        if (string.IsNullOrWhiteSpace(report.LastError))
        {
            BackupLastErrorText.Visibility = Visibility.Collapsed;
            BackupLastErrorText.Text = string.Empty;
        }
        else
        {
            BackupLastErrorText.Text = $"Latest error: {report.LastError}";
            BackupLastErrorText.Visibility = Visibility.Visible;
        }

        UpdateBackupBlockedInfo(report.BlockedReason);
    }

    private void UpdateBackupBlockedInfo(string? reason)
    {
        if (string.IsNullOrWhiteSpace(reason))
        {
            BackupBlockedInfoBar.IsOpen = false;
            return;
        }

        var guidance = reason;
        var actionText = string.Empty;
        var lower = reason.ToLowerInvariant();
        if (lower.Contains("open a personal drive", StringComparison.Ordinal) || lower.Contains("requires a personal drive", StringComparison.Ordinal))
        {
            guidance = $"{reason} Open or create a personal drive; shared drives cannot receive encrypted device backups.";
            actionText = "Open drives";
        }
        else if (lower.Contains("enable encryption", StringComparison.Ordinal))
        {
            guidance = $"{reason} Photo backup is encrypted-only, so enable vault encryption before media can upload.";
            actionText = "Enable encryption";
        }
        else if (lower.Contains("unlock encryption", StringComparison.Ordinal))
        {
            guidance = $"{reason} Unlocking the vault resumes queued encrypted backups without exposing plaintext.";
            actionText = "Unlock vault";
        }

        BackupBlockedInfoBar.Title = "Photo backup is blocked";
        BackupBlockedInfoBar.Message = guidance;
        BackupBlockedActionBtn.Content = string.IsNullOrEmpty(actionText) ? "Resolve" : actionText;
        BackupBlockedActionBtn.Visibility = string.IsNullOrEmpty(actionText) ? Visibility.Collapsed : Visibility.Visible;
        BackupBlockedInfoBar.IsOpen = true;
    }

    private void BackupBlockedAction_Click(object sender, RoutedEventArgs e)
    {
        var reason = _backupStatus?.BlockedReason?.ToLowerInvariant() ?? string.Empty;
        if (reason.Contains("personal drive", StringComparison.Ordinal))
        {
            ShowMainShell("drives");
            return;
        }
        _ = HandleVaultActionAsync();
    }

    private void BackupConfigToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_backupControlsUpdating || _backupStatus is null) return;
        _core.BackupConfigure(
            BackupEnabledToggle.IsOn,
            BackupPhotosToggle.IsOn,
            BackupVideosToggle.IsOn,
            _backupStatus.DestinationParentId);
    }

    private async void BackupAddSource_Click(object sender, RoutedEventArgs e)
    {
        if (_currentChannel is null)
        {
            ShowInfo("No drive open", "Open a personal drive before adding a photo backup source.", InfoBarSeverity.Warning);
            return;
        }

        var picker = new FolderPicker();
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        picker.FileTypeFilter.Add("*");
        var folder = await picker.PickSingleFolderAsync();
        if (folder is null || string.IsNullOrWhiteSpace(folder.Path)) return;

        var defaultName = new DirectoryInfo(folder.Path).Name;
        var nameBox = new TextBox
        {
            Header = "Source display name",
            Text = string.IsNullOrWhiteSpace(defaultName) ? "Photos" : defaultName
        };
        var stack = new StackPanel { Spacing = 10, MinWidth = 420 };
        stack.Children.Add(new TextBlock
        {
            Text = folder.Path,
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap
        });
        stack.Children.Add(nameBox);
        stack.Children.Add(new TextBlock
        {
            Text = "TDrive watches this folder for photos and videos, then uploads encrypted copies under Photo backup on the open drive.",
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap
        });
        var dialog = new ContentDialog
        {
            Title = "Add photo backup source",
            Content = stack,
            PrimaryButtonText = "Add source",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;
        var name = nameBox.Text.Trim();
        _core.BackupAddSource(folder.Path, string.IsNullOrWhiteSpace(name) ? null : name);
    }

    private async void BackupRemoveSource_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not Button { Tag: string sourceId }) return;
        var source = _backupSources.FirstOrDefault(s => s.Id == sourceId);
        var dialog = new ContentDialog
        {
            Title = "Remove backup source?",
            Content = source is null
                ? "Stop watching this source? Existing backups remain in the drive."
                : $"Stop watching \"{source.Name}\"? Existing backups remain in the drive; pending uploads from this source are removed.",
            PrimaryButtonText = "Remove source",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            _core.BackupRemoveSource(sourceId);
        }
    }

    private void BackupPause_Click(object sender, RoutedEventArgs e) => _core.BackupPause();
    private void BackupResume_Click(object sender, RoutedEventArgs e) => _core.BackupResume();
    private void BackupRetryAll_Click(object sender, RoutedEventArgs e) => _core.BackupRetry();
    private void BackupRefresh_Click(object sender, RoutedEventArgs e) => _core.BackupStatus();

    private void BackupRetryJob_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string key }) _core.BackupRetry(key);
    }
}
