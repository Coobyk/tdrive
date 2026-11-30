using System.ComponentModel;
using System.Runtime.CompilerServices;
using System.Text.Json.Serialization;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;

namespace TDrive.WinUI;

public sealed class AppConfigDto
{
    [JsonPropertyName("api_id")]
    public int ApiId { get; set; }

    [JsonPropertyName("api_hash")]
    public string ApiHash { get; set; } = string.Empty;

    [JsonPropertyName("last_channel_id")]
    public long? LastChannelId { get; set; }

    [JsonPropertyName("download_dir")]
    public string? DownloadDir { get; set; }

    [JsonPropertyName("upload_limit")]
    public int UploadLimit { get; set; } = 3;

    [JsonPropertyName("grid_view")]
    public bool GridView { get; set; }

    [JsonPropertyName("auto_check_updates")]
    public bool AutoCheckUpdates { get; set; } = true;
}

public sealed class ChannelDto
{
    [JsonPropertyName("id")]
    public long Id { get; set; }

    [JsonPropertyName("access_hash")]
    public long AccessHash { get; set; }

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("kind")]
    public string Kind { get; set; } = "broadcast";

    [JsonPropertyName("is_personal")]
    public bool IsPersonal { get; set; }

    public string KindLabel => IsPersonal ? "Personal Drive" : "Shared Drive";
    public Visibility ShareManageVisibility => IsPersonal ? Visibility.Collapsed : Visibility.Visible;
    public string IconGlyph => IsPersonal ? "\uE753" : "\uE902";
}

public sealed class AccountDto
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("label")]
    public string Label { get; set; } = string.Empty;

    [JsonPropertyName("drives")]
    public List<string> Drives { get; set; } = [];

    [JsonIgnore]
    public bool IsActive { get; set; }

    public string StatusBadge => IsActive ? "Active" : string.Empty;
    public string DrivesSummary => Drives.Count == 0
        ? "No cached drives"
        : string.Join(", ", Drives);
}

public sealed class FolderDto
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("parent")]
    public string Parent { get; set; } = string.Empty;

    [JsonPropertyName("tombstoned")]
    public bool Tombstoned { get; set; }

    [JsonPropertyName("revision")]
    public long Revision { get; set; }
}

public sealed class FileDto
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("msg_id")]
    public long MsgId { get; set; }

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("size")]
    public long Size { get; set; }

    [JsonPropertyName("logical_size")]
    public long LogicalSize { get; set; }

    [JsonPropertyName("parent")]
    public string Parent { get; set; } = string.Empty;

    [JsonPropertyName("upload_time")]
    public long UploadTime { get; set; }

    [JsonPropertyName("tombstoned")]
    public bool Tombstoned { get; set; }

    [JsonPropertyName("encrypted")]
    public bool Encrypted { get; set; }

    [JsonPropertyName("part_count")]
    public int PartCount { get; set; }

    [JsonPropertyName("revision")]
    public long Revision { get; set; }

    [JsonPropertyName("has_thumb")]
    public bool HasThumb { get; set; }

    [JsonPropertyName("has_preview")]
    public bool HasPreview { get; set; }

    [JsonPropertyName("is_image")]
    public bool IsImage { get; set; }

    [JsonPropertyName("is_video")]
    public bool IsVideo { get; set; }
}

public sealed class PlaybackPositionDto
{
    [JsonPropertyName("drive_id")]
    public long DriveId { get; set; }

    [JsonPropertyName("object_id")]
    public string ObjectId { get; set; } = string.Empty;

    [JsonPropertyName("position_seconds")]
    public double PositionSeconds { get; set; }

    [JsonPropertyName("duration_seconds")]
    public double DurationSeconds { get; set; }

    [JsonPropertyName("updated_at")]
    public long UpdatedAt { get; set; }

    public bool IsPartial => PositionSeconds > 0.5 &&
        (DurationSeconds <= 0 || PositionSeconds < DurationSeconds * 0.95);

    public double ProgressPercent => DurationSeconds > 0
        ? Math.Clamp(PositionSeconds * 100.0 / DurationSeconds, 0.0, 100.0)
        : 0.0;

    public string ResumeLabel => $"Resume {FormatTimestamp(PositionSeconds)}";

    public static string FormatTimestamp(double seconds)
    {
        var span = TimeSpan.FromSeconds(Math.Max(0, seconds));
        return span.TotalHours >= 1
            ? $"{(int)span.TotalHours}:{span.Minutes:00}:{span.Seconds:00}"
            : $"{span.Minutes}:{span.Seconds:00}";
    }
}

public sealed class TrashDto
{
    [JsonPropertyName("object_id")]
    public string ObjectId { get; set; } = string.Empty;

    [JsonPropertyName("is_folder")]
    public bool IsFolder { get; set; }

    [JsonPropertyName("original_parent")]
    public string OriginalParent { get; set; } = string.Empty;

    [JsonPropertyName("original_name")]
    public string OriginalName { get; set; } = string.Empty;

    [JsonPropertyName("deleted_at")]
    public long DeletedAt { get; set; }

    [JsonPropertyName("purge_after")]
    public long PurgeAfter { get; set; }

    public string IconGlyph => IsFolder ? "\uE8B7" : "\uE8A5";
    public string KindLabel => IsFolder ? "Folder" : "File";
    public string DeletedLabel => DeletedAt > 0
        ? DateTimeOffset.FromUnixTimeSeconds(DeletedAt).ToLocalTime().ToString("yyyy-MM-dd HH:mm")
        : "";
}

public sealed class UnadoptedDto
{
    [JsonPropertyName("msg_id")]
    public long MsgId { get; set; }

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("size")]
    public long Size { get; set; }

    [JsonPropertyName("sender_id")]
    public long SenderId { get; set; }

    [JsonPropertyName("date")]
    public long Date { get; set; }

    public string SizeText => FormatBytes(Size);

    public static string FormatBytes(long bytes)
    {
        if (bytes < 0) return "0 B";
        string[] units = ["B", "KiB", "MiB", "GiB", "TiB"];
        double value = bytes;
        int idx = 0;
        while (value >= 1024.0 && idx < units.Length - 1)
        {
            value /= 1024.0;
            idx++;
        }
        return idx == 0 ? $"{bytes} B" : $"{value:0.#} {units[idx]}";
    }
}

public sealed class BreadcrumbSegment
{
    public string Id { get; init; } = string.Empty;
    public string Name { get; init; } = string.Empty;
    public override string ToString() => Name;
}

/// Local folder cosmetics. The shape intentionally matches the GPUI
/// client's folder_styles.json so both frontends can share a file.
public sealed class FolderStyleDto
{
    [JsonPropertyName("color")]
    public int Color { get; set; }

    [JsonPropertyName("badge")]
    public int Badge { get; set; }

    [JsonPropertyName("fav")]
    public bool Fav { get; set; }

    public bool IsDefault => Color == 0 && Badge == 0 && !Fav;
}

public sealed class UploadPick
{
    public string Path { get; init; } = string.Empty;
    public string Name { get; init; } = string.Empty;
    public bool IsDirectory { get; init; }
    public long FileCount { get; init; }
    public long Bytes { get; init; }

    public string MetaText => IsDirectory
        ? $"{FileCount} file(s) · {UnadoptedDto.FormatBytes(Bytes)}"
        : UnadoptedDto.FormatBytes(Bytes);

    public override string ToString() =>
        $"{(IsDirectory ? "Folder" : "File")}: {Name} — {MetaText}";
}

public sealed class DriveEntryViewModel : INotifyPropertyChanged
{
    private static readonly SolidColorBrush TransparentBrush = new(Colors.Transparent);
    private static readonly SolidColorBrush DefaultFolderBrush = new(ColorHelper.FromArgb(255, 96, 166, 232));
    private static readonly SolidColorBrush DefaultFileBrush = new(ColorHelper.FromArgb(255, 178, 188, 204));
    private static readonly SolidColorBrush DropTargetBrush = new(ColorHelper.FromArgb(70, 85, 145, 224));
    private static readonly SolidColorBrush[] FolderPalette =
    [
        new(ColorHelper.FromArgb(255, 0x8b, 0x93, 0xa0)),
        new(ColorHelper.FromArgb(255, 0xe0, 0x5d, 0x5d)),
        new(ColorHelper.FromArgb(255, 0xe0, 0x8f, 0x45)),
        new(ColorHelper.FromArgb(255, 0xd9, 0xb4, 0x3c)),
        new(ColorHelper.FromArgb(255, 0x4f, 0xae, 0x62)),
        new(ColorHelper.FromArgb(255, 0x3f, 0xa8, 0xa0)),
        new(ColorHelper.FromArgb(255, 0x55, 0x91, 0xe0)),
        new(ColorHelper.FromArgb(255, 0x9a, 0x6f, 0xd8)),
    ];

    private static readonly string[] BadgeGlyphs = ["\uE734", "\uEB51", "\uE8D6", "\uE943", "\uE82D"];

    private BitmapImage? _thumbnail;
    private bool _isCut;
    private bool _isPending;
    private bool _isDropTarget;
    private int _folderColor;
    private int _folderBadge;
    private bool _isFavorite;
    private PlaybackPositionDto? _playbackPosition;

    public string Id { get; init; } = string.Empty;
    public string Name { get; init; } = string.Empty;
    public string Parent { get; init; } = string.Empty;
    public string ParentPath { get; init; } = string.Empty;
    public bool IsFolder { get; init; }
    public long LogicalSize { get; init; }
    public long StoredSize { get; init; }
    public long UploadTime { get; init; }
    public bool Encrypted { get; init; }
    public bool HasThumb { get; init; }
    public bool HasPreview { get; init; }
    public bool IsImage { get; init; }
    public bool IsVideo { get; init; }
    public int PartCount { get; init; }

    public string SizeText => IsFolder ? "Folder" : UnadoptedDto.FormatBytes(LogicalSize);

    public string DateText => UploadTime > 0
        ? DateTimeOffset.FromUnixTimeSeconds(UploadTime).ToLocalTime().ToString("yyyy-MM-dd HH:mm")
        : string.Empty;

    public string BadgesText
    {
        get
        {
            var parts = new List<string>();
            if (Encrypted) parts.Add("Encrypted");
            if (PartCount > 1) parts.Add($"{PartCount} parts");
            if (PlaybackPosition?.IsPartial == true) parts.Add(PlaybackPosition.ResumeLabel);
            if (IsFavorite) parts.Add("Pinned");
            return string.Join(" · ", parts);
        }
    }

    public string IconGlyph
    {
        get
        {
            if (IsFolder) return "\uE838";
            if (IsImage) return "\uE91B";
            if (IsVideo) return "\uE714";
            var ext = Path.GetExtension(Name).ToLowerInvariant();
            return ext switch
            {
                ".mp3" or ".flac" or ".wav" or ".ogg" or ".m4a" => "\uE8D6",
                ".zip" or ".7z" or ".tar" or ".gz" or ".rar" => "\uF012",
                ".pdf" or ".doc" or ".docx" or ".txt" or ".md" => "\uE8A5",
                _ => "\uE7C3"
            };
        }
    }

    public int FolderColor
    {
        get => _folderColor;
        set
        {
            if (_folderColor == value) return;
            _folderColor = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(IconForeground));
            OnPropertyChanged(nameof(FolderTileBackground));
        }
    }

    public int FolderBadge
    {
        get => _folderBadge;
        set
        {
            if (_folderBadge == value) return;
            _folderBadge = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(FolderBadgeGlyph));
            OnPropertyChanged(nameof(FolderBadgeVisibility));
        }
    }

    public PlaybackPositionDto? PlaybackPosition
    {
        get => _playbackPosition;
        set
        {
            if (Equals(_playbackPosition, value)) return;
            _playbackPosition = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(PlaybackResumeVisibility));
            OnPropertyChanged(nameof(PlaybackResumePercent));
            OnPropertyChanged(nameof(PlaybackResumeText));
            OnPropertyChanged(nameof(BadgesText));
        }
    }

    public Visibility PlaybackResumeVisibility => PlaybackPosition?.IsPartial == true ? Visibility.Visible : Visibility.Collapsed;
    public double PlaybackResumePercent => PlaybackPosition?.ProgressPercent ?? 0.0;
    public string PlaybackResumeText => PlaybackPosition?.ResumeLabel ?? string.Empty;

    public bool IsFavorite
    {
        get => _isFavorite;
        set
        {
            if (_isFavorite == value) return;
            _isFavorite = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(BadgesText));
        }
    }

    public bool IsCut
    {
        get => _isCut;
        set
        {
            if (_isCut == value) return;
            _isCut = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(Opacity));
        }
    }

    public bool IsPending
    {
        get => _isPending;
        set
        {
            if (_isPending == value) return;
            _isPending = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(Opacity));
            OnPropertyChanged(nameof(PendingVisibility));
        }
    }

    public bool IsDropTarget
    {
        get => _isDropTarget;
        set
        {
            if (_isDropTarget == value) return;
            _isDropTarget = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(DropHighlight));
        }
    }

    public double Opacity => IsPending ? 0.58 : IsCut ? 0.48 : 1.0;
    public Brush DropHighlight => IsDropTarget ? DropTargetBrush : TransparentBrush;
    public Visibility PendingVisibility => IsPending ? Visibility.Visible : Visibility.Collapsed;
    public string PendingText => "Updating…";
    public Brush IconForeground => IsFolder && FolderColor > 0
        ? FolderPalette[Math.Clamp(FolderColor - 1, 0, FolderPalette.Length - 1)]
        : IsFolder ? DefaultFolderBrush : DefaultFileBrush;
    public Brush FolderTileBackground => IsFolder && FolderColor > 0
        ? new SolidColorBrush(ColorHelper.FromArgb(36,
            ((SolidColorBrush)IconForeground).Color.R,
            ((SolidColorBrush)IconForeground).Color.G,
            ((SolidColorBrush)IconForeground).Color.B))
        : TransparentBrush;
    public string FolderBadgeGlyph => IsFolder && FolderBadge > 0 && FolderBadge <= BadgeGlyphs.Length
        ? BadgeGlyphs[FolderBadge - 1]
        : string.Empty;
    public Visibility FolderBadgeVisibility => string.IsNullOrEmpty(FolderBadgeGlyph) ? Visibility.Collapsed : Visibility.Visible;
    public Visibility ParentPathVisibility => string.IsNullOrWhiteSpace(ParentPath) ? Visibility.Collapsed : Visibility.Visible;

    public BitmapImage? Thumbnail
    {
        get => _thumbnail;
        set
        {
            _thumbnail = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(ThumbnailVisibility));
            OnPropertyChanged(nameof(GlyphVisibility));
        }
    }

    public Visibility ThumbnailVisibility => _thumbnail is not null ? Visibility.Visible : Visibility.Collapsed;
    public Visibility GlyphVisibility => _thumbnail is null ? Visibility.Visible : Visibility.Collapsed;

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged([CallerMemberName] string? name = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
}

public sealed class TransferViewModel : INotifyPropertyChanged
{
    private string _label = string.Empty;
    private string _detailText = string.Empty;
    private long _sent;
    private long _total;
    private string _state = "active";

    public string Id { get; init; } = string.Empty;

    public string Label
    {
        get => _label;
        set { _label = value; OnPropertyChanged(); }
    }

    public string DetailText
    {
        get => _detailText;
        set
        {
            _detailText = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(DetailVisibility));
        }
    }

    public Visibility DetailVisibility => string.IsNullOrWhiteSpace(DetailText) ? Visibility.Collapsed : Visibility.Visible;

    public long Sent
    {
        get => _sent;
        set { _sent = value; NotifyProgress(); }
    }

    public long Total
    {
        get => _total;
        set { _total = value; NotifyProgress(); }
    }

    public string State
    {
        get => _state;
        set
        {
            _state = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(StatusText));
            OnPropertyChanged(nameof(CanPause));
            OnPropertyChanged(nameof(CanResume));
            OnPropertyChanged(nameof(CanCancel));
        }
    }

    public double ProgressPercent => Total > 0 ? Math.Clamp(Sent * 100.0 / Total, 0.0, 100.0) : (State == "done" ? 100.0 : 0.0);

    public string StatusText => State switch
    {
        "done" => $"Done · {UnadoptedDto.FormatBytes(Total)}",
        "paused" => $"Paused · {UnadoptedDto.FormatBytes(Sent)} / {UnadoptedDto.FormatBytes(Total)}",
        "failed" => "Failed",
        _ => $"{UnadoptedDto.FormatBytes(Sent)} / {UnadoptedDto.FormatBytes(Total)} ({ProgressPercent:0}%)"
    };

    public Visibility CanPause => State == "active" ? Visibility.Visible : Visibility.Collapsed;
    public Visibility CanResume => State == "paused" ? Visibility.Visible : Visibility.Collapsed;
    public Visibility CanCancel => State is "active" or "paused" ? Visibility.Visible : Visibility.Collapsed;

    private void NotifyProgress()
    {
        OnPropertyChanged(nameof(Sent));
        OnPropertyChanged(nameof(Total));
        OnPropertyChanged(nameof(ProgressPercent));
        OnPropertyChanged(nameof(StatusText));
    }

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged([CallerMemberName] string? name = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
}

public sealed class SourceCandidateDto
{
    [JsonPropertyName("kind")] public string Kind { get; set; } = string.Empty;
    [JsonPropertyName("id")] public long Id { get; set; }
    [JsonPropertyName("access_hash")] public long AccessHash { get; set; }
    [JsonPropertyName("title")] public string Title { get; set; } = string.Empty;
    [JsonPropertyName("username")] public string Username { get; set; } = string.Empty;
    [JsonPropertyName("forum")] public bool Forum { get; set; }
    [JsonPropertyName("protected")] public bool Protected { get; set; }
    [JsonPropertyName("connected")] public bool Connected { get; set; }
    [JsonPropertyName("generation")] public string? Generation { get; set; }

    public string KindLabel => SourceDtoFormatting.PeerKindLabel(Kind);
    public string Subtitle
    {
        get
        {
            var parts = new List<string> { KindLabel };
            if (!string.IsNullOrWhiteSpace(Username)) parts.Add("@" + Username.TrimStart('@'));
            if (Forum) parts.Add("forum");
            if (Connected) parts.Add("connected");
            return string.Join(" · ", parts);
        }
    }

    public override string ToString() => $"{Title} — {Subtitle}";
}

public sealed class SourceConnectionDto
{
    [JsonPropertyName("kind")] public string Kind { get; set; } = string.Empty;
    [JsonPropertyName("id")] public long Id { get; set; }
    [JsonPropertyName("access_hash")] public long AccessHash { get; set; }
    [JsonPropertyName("title")] public string Title { get; set; } = string.Empty;
    [JsonPropertyName("username")] public string Username { get; set; } = string.Empty;
    [JsonPropertyName("forum")] public bool Forum { get; set; }
    [JsonPropertyName("protected")] public bool Protected { get; set; }
    [JsonPropertyName("generation")] public string Generation { get; set; } = string.Empty;
    [JsonPropertyName("public_resolved")] public bool PublicResolved { get; set; }
    [JsonPropertyName("connected_at")] public long ConnectedAt { get; set; }

    public string Key => SourceDtoFormatting.ConnectionKey(Kind, Id);
    public string KindLabel => SourceDtoFormatting.PeerKindLabel(Kind);
    public string Subtitle
    {
        get
        {
            var parts = new List<string> { KindLabel };
            if (!string.IsNullOrWhiteSpace(Username)) parts.Add("@" + Username.TrimStart('@'));
            if (Forum) parts.Add("forum");
            if (Protected) parts.Add("protected");
            return string.Join(" · ", parts);
        }
    }
}

public sealed class SourceGroupDto
{
    [JsonPropertyName("id")] public string Id { get; set; } = string.Empty;
    [JsonPropertyName("name")] public string Name { get; set; } = string.Empty;
}

public sealed class SourceGroupAssignmentDto
{
    [JsonPropertyName("peer_kind")] public string PeerKind { get; set; } = string.Empty;
    [JsonPropertyName("peer_id")] public long PeerId { get; set; }
    [JsonPropertyName("generation")] public string Generation { get; set; } = string.Empty;
    [JsonPropertyName("group_id")] public string GroupId { get; set; } = string.Empty;
}

public sealed class SourceOrganizationDto
{
    [JsonPropertyName("groups")] public List<SourceGroupDto> Groups { get; set; } = [];
    [JsonPropertyName("assignments")] public List<SourceGroupAssignmentDto> Assignments { get; set; } = [];
}

public static class SourceDtoFormatting
{
    public static string ConnectionKey(string kind, long id) => kind + ":" + id;

    public static string PeerKindLabel(string kind) => kind switch
    {
        "user" => "User",
        "bot" => "Bot",
        "saved" => "Saved Messages",
        "group" => "Group",
        "supergroup" => "Supergroup",
        "channel" => "Channel",
        _ => kind
    };
}

public sealed class SourceForumTopicDto
{
    [JsonPropertyName("id")] public long Id { get; set; }
    [JsonPropertyName("title")] public string Title { get; set; } = string.Empty;
    [JsonPropertyName("icon_color")] public int IconColor { get; set; }
    [JsonPropertyName("icon_emoji_id")] public string IconEmojiId { get; set; } = string.Empty;
    [JsonPropertyName("closed")] public bool Closed { get; set; }
    [JsonPropertyName("hidden")] public bool Hidden { get; set; }
}

public sealed class SourceMediaItemDto
{
    [JsonPropertyName("msg_id")] public long MsgId { get; set; }
    [JsonPropertyName("topic_id")] public long TopicId { get; set; }
    [JsonPropertyName("date")] public long Date { get; set; }
    [JsonPropertyName("name")] public string Name { get; set; } = string.Empty;
    [JsonPropertyName("size")] public long Size { get; set; }
    [JsonPropertyName("duration")] public long Duration { get; set; }
    [JsonPropertyName("mime_type")] public string MimeType { get; set; } = string.Empty;
    [JsonPropertyName("kind")] public string Kind { get; set; } = string.Empty;
    [JsonPropertyName("caption")] public string Caption { get; set; } = string.Empty;
    [JsonPropertyName("width")] public int Width { get; set; }
    [JsonPropertyName("height")] public int Height { get; set; }
    [JsonPropertyName("grouped_id")] public long? GroupedId { get; set; }
    [JsonPropertyName("streamable")] public bool Streamable { get; set; }
    [JsonPropertyName("protected")] public bool Protected { get; set; }
    [JsonPropertyName("block_reason")] public string BlockReason { get; set; } = string.Empty;
    [JsonPropertyName("telegram_url")] public string TelegramUrl { get; set; } = string.Empty;
    [JsonPropertyName("copy_identity")] public string CopyIdentity { get; set; } = string.Empty;
    [JsonPropertyName("fast_copy")] public bool FastCopy { get; set; }
}

public sealed class SourceMediaPageDto
{
    [JsonPropertyName("peer_kind")] public string PeerKind { get; set; } = string.Empty;
    [JsonPropertyName("peer_id")] public long PeerId { get; set; }
    [JsonPropertyName("generation")] public string Generation { get; set; } = string.Empty;
    [JsonPropertyName("items")] public List<SourceMediaItemDto> Items { get; set; } = [];
    [JsonPropertyName("forum")] public bool Forum { get; set; }
    [JsonPropertyName("topic_id")] public long TopicId { get; set; }
    [JsonPropertyName("topics")] public List<SourceForumTopicDto> Topics { get; set; } = [];
    [JsonPropertyName("next_offset_id")] public long NextOffsetId { get; set; }
    [JsonPropertyName("has_more")] public bool HasMore { get; set; }
}

public sealed class SourceTopicPageDto
{
    [JsonPropertyName("peer_kind")] public string PeerKind { get; set; } = string.Empty;
    [JsonPropertyName("peer_id")] public long PeerId { get; set; }
    [JsonPropertyName("generation")] public string Generation { get; set; } = string.Empty;
    [JsonPropertyName("forum")] public bool Forum { get; set; }
    [JsonPropertyName("topics")] public List<SourceForumTopicDto> Topics { get; set; } = [];
    [JsonPropertyName("next_offset_date")] public long NextOffsetDate { get; set; }
    [JsonPropertyName("next_offset_id")] public long NextOffsetId { get; set; }
    [JsonPropertyName("next_offset_topic")] public long NextOffsetTopic { get; set; }
    [JsonPropertyName("has_more")] public bool HasMore { get; set; }
}

public sealed class SourceListRowViewModel
{
    public required string Key { get; init; }
    public bool IsGroup { get; init; }
    public SourceGroupDto? Group { get; init; }
    public SourceConnectionDto? Connection { get; init; }
    public string Title { get; init; } = string.Empty;
    public string Subtitle { get; init; } = string.Empty;
    public int IndentLevel { get; init; }

    public Thickness Indent => new(IndentLevel * 18, 0, 0, 0);
    public Visibility GroupVisibility => IsGroup && Group is not null ? Visibility.Visible : Visibility.Collapsed;
    public Visibility ConnectionVisibility => IsGroup ? Visibility.Collapsed : Visibility.Visible;
    public string IconGlyph => IsGroup ? "\uE8B7" : Connection?.Kind == "saved" ? "\uE718" : "\uE8D4";
}

public sealed class SourceTopicRowViewModel
{
    public long Id { get; init; }
    public string Title { get; init; } = string.Empty;
    public string Subtitle { get; init; } = string.Empty;
    public bool IsAllTopics { get; init; }
}

public sealed class SourceMediaItemViewModel : INotifyPropertyChanged
{
    private BitmapImage? _thumbnail;
    private string _albumHeader = string.Empty;

    public SourceMediaItemViewModel(SourceMediaItemDto item)
    {
        Item = item;
    }

    public SourceMediaItemDto Item { get; }
    public long MsgId => Item.MsgId;
    public long TopicId => Item.TopicId;
    public long? GroupedId => Item.GroupedId;
    public string Name => Item.Name;
    public string Caption => Item.Caption;
    public string CopyIdentity => Item.CopyIdentity;
    public bool FastCopy => Item.FastCopy;
    public bool Streamable => Item.Streamable;
    public string TelegramUrl => Item.TelegramUrl;
    public string Kind => Item.Kind;
    public bool IsImage => Item.Kind == "image";
    public bool IsVideo => Item.Kind == "video";
    public bool IsAudio => Item.Kind == "audio";
    public bool IsPlayable => Item.Streamable && (IsVideo || IsAudio);
    public bool CanFastCopy => Item.FastCopy && !string.IsNullOrEmpty(Item.CopyIdentity);
    public bool CanEncryptedCopy => !string.IsNullOrEmpty(Item.CopyIdentity);

    public string SizeText => UnadoptedDto.FormatBytes(Item.Size);
    public string DateText => Item.Date > 0
        ? DateTimeOffset.FromUnixTimeSeconds(Item.Date).ToLocalTime().ToString("yyyy-MM-dd HH:mm")
        : string.Empty;
    public string KindLabel => Item.Kind switch
    {
        "image" => "Photo",
        "video" => "Video",
        "audio" => "Audio",
        _ => "Document"
    };
    public string IconGlyph => Item.Kind switch
    {
        "image" => "\uE91B",
        "video" => "\uE714",
        "audio" => "\uE8D6",
        _ => "\uE8A5"
    };
    public string MetaText
    {
        get
        {
            var parts = new List<string> { SizeText };
            if (Item.Duration > 0) parts.Add(TimeSpan.FromSeconds(Item.Duration).ToString(@"mm\:ss"));
            if (Item.Width > 0 && Item.Height > 0) parts.Add($"{Item.Width}×{Item.Height}");
            return string.Join(" · ", parts);
        }
    }
    public string CaptionPreview => string.IsNullOrWhiteSpace(Item.Caption)
        ? string.Empty
        : Item.Caption.Length <= 140 ? Item.Caption : Item.Caption[..140] + "…";
    public Visibility CaptionVisibility => string.IsNullOrWhiteSpace(CaptionPreview) ? Visibility.Collapsed : Visibility.Visible;
    public string BlockedText => string.IsNullOrWhiteSpace(Item.BlockReason) ? string.Empty : $"Blocked: {Item.BlockReason}";
    public Visibility BlockedVisibility => string.IsNullOrWhiteSpace(Item.BlockReason) ? Visibility.Collapsed : Visibility.Visible;
    public Visibility PlayVisibility => IsPlayable ? Visibility.Visible : Visibility.Collapsed;

    public BitmapImage? Thumbnail
    {
        get => _thumbnail;
        private set
        {
            _thumbnail = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(ThumbnailVisibility));
            OnPropertyChanged(nameof(IconVisibility));
        }
    }

    public Visibility ThumbnailVisibility => Thumbnail is not null ? Visibility.Visible : Visibility.Collapsed;
    public Visibility IconVisibility => Thumbnail is null ? Visibility.Visible : Visibility.Collapsed;

    public string AlbumHeader
    {
        get => _albumHeader;
        private set
        {
            _albumHeader = value;
            OnPropertyChanged();
            OnPropertyChanged(nameof(AlbumHeaderVisibility));
        }
    }
    public Visibility AlbumHeaderVisibility => string.IsNullOrEmpty(AlbumHeader) ? Visibility.Collapsed : Visibility.Visible;

    public void SetThumbnailUrl(string url)
    {
        try
        {
            Thumbnail = new BitmapImage(new Uri(url));
        }
        catch
        {
            Thumbnail = null;
        }
    }

    public void SetAlbumHeader(string value) => AlbumHeader = value;

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged([CallerMemberName] string? name = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
}
