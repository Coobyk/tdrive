using System.Text.Json;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private static string PlaybackKey(long driveId, string objectId) => $"{driveId}:{objectId}";

    private string? CurrentPlaybackKey(string objectId) =>
        _currentChannel is null ? null : PlaybackKey(_currentChannel.Id, objectId);

    private PlaybackPositionDto? CachedPlaybackPosition(string objectId)
    {
        var key = CurrentPlaybackKey(objectId);
        return key is not null && _playbackPositions.TryGetValue(key, out var position) ? position : null;
    }

    private void RequestPlaybackPositionIfNeeded(string objectId)
    {
        if (_currentChannel is null) return;
        var key = PlaybackKey(_currentChannel.Id, objectId);
        if (_playbackPositions.ContainsKey(key) || !_playbackPositionRequested.Add(key)) return;
        _core.GetPlaybackPosition(_currentChannel.Id, objectId);
    }

    private void ApplyPlaybackPositionToVisibleEntry(string objectId, PlaybackPositionDto? position)
    {
        foreach (var entry in _visibleEntries.Where(e => e.Id == objectId))
        {
            entry.PlaybackPosition = position;
        }
    }

    private void HandlePlaybackPositionEvent(JsonElement root)
    {
        var objectId = root.TryGetProperty("object_id", out var objectProp) ? objectProp.GetString() : null;
        var driveId = root.TryGetProperty("drive_id", out var driveProp) && driveProp.TryGetInt64(out var id) ? id : _currentChannel?.Id;
        if (string.IsNullOrEmpty(objectId) || driveId is null) return;

        PlaybackPositionDto? position = null;
        if (root.TryGetProperty("position", out var posProp) && posProp.ValueKind == JsonValueKind.Object)
        {
            position = JsonSerializer.Deserialize<PlaybackPositionDto>(posProp.GetRawText());
        }

        var key = PlaybackKey(driveId.Value, objectId);
        if (position is null)
        {
            _playbackPositions.Remove(key);
        }
        else
        {
            if (position.DriveId == 0) position.DriveId = driveId.Value;
            if (string.IsNullOrEmpty(position.ObjectId)) position.ObjectId = objectId;
            _playbackPositions[key] = position;
        }

        if (_currentChannel is not null && driveId.Value == _currentChannel.Id)
        {
            ApplyPlaybackPositionToVisibleEntry(objectId, position);
        }
    }
}
