using System.Text.Json.Serialization;
using Microsoft.UI;
using Microsoft.UI.Xaml.Media;

namespace TDrive.WinUI;

public sealed class ActivityEntry
{
    private static readonly SolidColorBrush SuccessBrush = new(ColorHelper.FromArgb(255, 76, 175, 112));
    private static readonly SolidColorBrush FailureBrush = new(ColorHelper.FromArgb(255, 224, 93, 93));

    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("kind")]
    public string Kind { get; set; } = string.Empty;

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("detail")]
    public string Detail { get; set; } = string.Empty;

    [JsonPropertyName("success")]
    public bool Success { get; set; }

    [JsonPropertyName("read")]
    public bool Read { get; set; }

    [JsonPropertyName("timestamp")]
    public DateTimeOffset Timestamp { get; set; }

    [JsonIgnore]
    public string TimeText => Timestamp.ToLocalTime().ToString("yyyy-MM-dd HH:mm");

    [JsonIgnore]
    public string IconGlyph => Kind switch
    {
        "upload" => "\uE898",
        "download" => "\uE896",
        "delete" => "\uE74D",
        "rename" => "\uE8AC",
        "import" => "\uE8B5",
        "backup" => "\uE753",
        "mount" => "\uE88E",
        "move" => "\uE8AB",
        "copy" => "\uE8C8",
        _ => "\uE946"
    };

    [JsonIgnore]
    public Brush IconForeground => Success ? SuccessBrush : FailureBrush;
}
