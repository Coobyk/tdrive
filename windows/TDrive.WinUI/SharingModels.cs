using System.Text.Json.Serialization;
using Microsoft.UI.Xaml;

namespace TDrive.WinUI;

public sealed class JoinRequestDto
{
    [JsonPropertyName("user_id")]
    public long UserId { get; set; }

    [JsonPropertyName("access_hash")]
    public long AccessHash { get; set; }

    [JsonPropertyName("display_name")]
    public string DisplayName { get; set; } = string.Empty;

    [JsonPropertyName("username")]
    public string Username { get; set; } = string.Empty;

    [JsonPropertyName("requested_at")]
    public long RequestedAt { get; set; }

    [JsonPropertyName("about")]
    public string About { get; set; } = string.Empty;

    public string Title => string.IsNullOrWhiteSpace(DisplayName) ? $"User {UserId}" : DisplayName;
    public string UsernameLabel => string.IsNullOrWhiteSpace(Username) ? string.Empty : $"@{Username}";
    public string RequestedLabel => RequestedAt > 0
        ? DateTimeOffset.FromUnixTimeSeconds(RequestedAt).ToLocalTime().ToString("yyyy-MM-dd HH:mm")
        : string.Empty;
    public Visibility AboutVisibility => string.IsNullOrWhiteSpace(About) ? Visibility.Collapsed : Visibility.Visible;
}
