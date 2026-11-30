using System.Collections.ObjectModel;
using System.Text.Json.Serialization;

namespace TDrive.WinUI;

public sealed class GalleryMediaFileDto
{
    [JsonPropertyName("id")] public string Id { get; set; } = string.Empty;
    [JsonPropertyName("msg_id")] public long MsgId { get; set; }
    [JsonPropertyName("name")] public string Name { get; set; } = string.Empty;
    [JsonPropertyName("size")] public long Size { get; set; }
    [JsonPropertyName("parent")] public string Parent { get; set; } = string.Empty;
    [JsonPropertyName("upload_time")] public long UploadTime { get; set; }
    [JsonPropertyName("tombstoned")] public bool Tombstoned { get; set; }
    [JsonPropertyName("encrypted")] public bool Encrypted { get; set; }
    [JsonPropertyName("part_count")] public int PartCount { get; set; }
    [JsonPropertyName("revision")] public long Revision { get; set; }
}

public sealed class GalleryMediaItemDto
{
    [JsonPropertyName("file")] public GalleryMediaFileDto File { get; set; } = new();
    [JsonPropertyName("logical_size")] public long LogicalSize { get; set; }
    [JsonPropertyName("parent_path")] public string ParentPath { get; set; } = string.Empty;
    [JsonPropertyName("has_thumb")] public bool HasThumb { get; set; }
    [JsonPropertyName("has_preview")] public bool HasPreview { get; set; }
    [JsonPropertyName("is_image")] public bool IsImage { get; set; }
    [JsonPropertyName("is_video")] public bool IsVideo { get; set; }

    public FileDto ToFileDto() => new()
    {
        Id = File.Id,
        MsgId = File.MsgId,
        Name = File.Name,
        Size = File.Size,
        LogicalSize = LogicalSize,
        Parent = File.Parent,
        UploadTime = File.UploadTime,
        Tombstoned = File.Tombstoned,
        Encrypted = File.Encrypted,
        PartCount = File.PartCount,
        Revision = File.Revision,
        HasThumb = HasThumb,
        HasPreview = HasPreview,
        IsImage = IsImage,
        IsVideo = IsVideo
    };
}

public sealed class GalleryPageDto
{
    [JsonPropertyName("items")] public List<GalleryMediaItemDto> Items { get; set; } = [];
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; set; }
    [JsonPropertyName("total")] public int Total { get; set; }
    [JsonPropertyName("filter")] public string Filter { get; set; } = "all";
}

public sealed class GalleryGroupViewModel : ObservableCollection<DriveEntryViewModel>
{
    public required string Key { get; init; }
    public required string Title { get; init; }
}
