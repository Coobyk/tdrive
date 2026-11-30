using System.Diagnostics;
using System.Text.Json;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Media.Core;
using Windows.Media.Playback;
using Windows.Media.Streaming.Adaptive;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    // ── Stream request correlation ────────────────────────────────────────

    private PendingStreamRequest? QueueStreamRequest(string fileId, StreamRequestPurpose purpose)
    {
        PrunePendingStreamRequests();
        if (!_filesById.TryGetValue(fileId, out var file)) return null;
        var request = new PendingStreamRequest
        {
            FileId = fileId,
            FileName = file.Name,
            Purpose = purpose,
            CreatedAt = DateTimeOffset.UtcNow
        };
        _pendingStreamRequests.Add(request);
        _core.Stream(fileId);
        return request;
    }

    private void PrunePendingStreamRequests()
    {
        var now = DateTimeOffset.UtcNow;
        for (var i = _pendingStreamRequests.Count - 1; i >= 0; i--)
        {
            var request = _pendingStreamRequests[i];
            if (now - request.CreatedAt <= StreamRequestTimeout) continue;
            _pendingStreamRequests.RemoveAt(i);
            if (request.Purpose == StreamRequestPurpose.InAppPlayer && request.FileId == _playerFileId)
            {
                ShowVideoExternalFallback("Timed out while opening the stream. You can try the external-player handoff instead.");
            }
        }
    }

    private static string StreamFileNameFromUrl(string url)
    {
        try
        {
            var uri = new Uri(url);
            return Uri.UnescapeDataString(uri.Segments.LastOrDefault() ?? string.Empty);
        }
        catch
        {
            return string.Empty;
        }
    }

    private PendingStreamRequest? TakePendingStreamRequest(string url)
    {
        if (_pendingStreamRequests.Count == 0) return null;
        PrunePendingStreamRequests();
        if (_pendingStreamRequests.Count == 0) return null;

        var streamName = StreamFileNameFromUrl(url);
        var index = string.IsNullOrEmpty(streamName)
            ? -1
            : _pendingStreamRequests.FindIndex(r => string.Equals(r.FileName, streamName, StringComparison.Ordinal));
        if (index < 0) index = 0;
        var request = _pendingStreamRequests[index];
        _pendingStreamRequests.RemoveAt(index);
        request.Completed = true;
        return request;
    }

    private void HandleStreamUrlEvent(JsonElement root)
    {
        var info = new StreamInfo
        {
            Url = root.TryGetProperty("url", out var urlProp) ? (urlProp.GetString() ?? "") : "",
            HlsUrl = root.TryGetProperty("hls_url", out var hlsProp) ? hlsProp.GetString() : null,
            PreviewUrl = root.TryGetProperty("preview_url", out var previewProp) ? previewProp.GetString() : null,
            MimeType = root.TryGetProperty("mime_type", out var mimeProp) ? (mimeProp.GetString() ?? "") : "",
            FfmpegAvailable = root.TryGetProperty("ffmpeg_available", out var ffmpegProp) && ffmpegProp.GetBoolean()
        };
        if (string.IsNullOrEmpty(info.Url)) return;

        var request = TakePendingStreamRequest(info.Url);
        if (request is null) return;
        if (request.Purpose == StreamRequestPurpose.ExternalHandoff)
        {
            OpenExternalStream(info);
            return;
        }
        if (request.Purpose == StreamRequestPurpose.InlineViewer)
        {
            HandleInlineViewerStream(request.FileId, info.Url, info.MimeType);
            return;
        }

        if (request.FileId != _playerFileId || _viewerKind != ViewerKind.Video)
        {
            return;
        }

        _playerStreamInfo = info;
        var generation = _playerSessionGeneration;
        _ = OpenPlayerMediaAsync(request.FileId, info, generation);
    }

    private void OpenExternalStream(StreamInfo info)
    {
        try
        {
            ShowInfo("External stream ready", "Opening the direct stream URL outside TDrive. The URL is also available for copying.", InfoBarSeverity.Success, copyText: info.Url);
            Process.Start(new ProcessStartInfo(info.Url) { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            ShowInfo("Could not open external stream", ex.Message, InfoBarSeverity.Error, copyText: info.Url);
        }
    }

    // ── Video session lifecycle ───────────────────────────────────────────

    private void BeginVideoPlayback(string fileId)
    {
        _playerSessionGeneration++;
        _playerFileId = fileId;
        _playerStreamInfo = null;
        _pendingResumePosition = CachedPlaybackPosition(fileId);
        _playerAwaitingInitialPosition = _pendingResumePosition is null;
        _playerDirectAttempted = false;
        _playerMediaOpened = false;
        _playerRestoreSettled = false;
        _playerUsingHls = false;
        _lastPersistedPositionSeconds = -1;

        ShowVideoLoading("Preparing video stream...");
        EnsureVideoPlayer();
        EnsurePlaybackTimer().Start();

        if (_currentChannel is not null)
        {
            _core.GetPlaybackPosition(_currentChannel.Id, fileId);
        }
        QueueStreamRequest(fileId, StreamRequestPurpose.InAppPlayer);
    }

    private void EndVideoSession(bool savePosition)
    {
        if (savePosition)
        {
            PersistCurrentPlaybackPosition(force: true);
        }

        _playerSessionGeneration++;
        _playerFileId = null;
        _playerStreamInfo = null;
        _pendingResumePosition = null;
        _playerAwaitingInitialPosition = false;
        _playerDirectAttempted = false;
        _playerMediaOpened = false;
        _playerRestoreSettled = false;
        _playerUsingHls = false;
        _lastPersistedPositionSeconds = -1;

        if (_playerFullscreen)
        {
            SetPlayerFullscreen(false);
        }
        ClearActiveMediaSource();
        VideoPlayer.PosterSource = null;
        VideoPlayer.Visibility = Visibility.Collapsed;
        ViewerExternalFallbackBtn.Visibility = Visibility.Collapsed;
        _playbackTimer?.Stop();
    }

    private void ShutdownVideoPlayer()
    {
        EndVideoSession(savePosition: true);
        if (_mediaPlayer is null) return;
        try
        {
            VideoPlayer.SetMediaPlayer(null);
            _mediaPlayer.Dispose();
        }
        catch
        {
            // Window teardown must not be blocked by media cleanup.
        }
        _mediaPlayer = null;
    }

    private MediaPlayer EnsureVideoPlayer()
    {
        if (_mediaPlayer is not null) return _mediaPlayer;

        var player = new MediaPlayer
        {
            AutoPlay = false,
            Volume = 0.85
        };
        player.MediaOpened += Player_MediaOpened;
        player.MediaFailed += Player_MediaFailed;
        player.MediaEnded += Player_MediaEnded;
        player.CurrentStateChanged += Player_CurrentStateChanged;
        _mediaPlayer = player;
        VideoPlayer.SetMediaPlayer(player);
        return player;
    }

    private DispatcherQueueTimer EnsurePlaybackTimer()
    {
        if (_playbackTimer is null)
        {
            _playbackTimer = DispatcherQueue.CreateTimer();
            _playbackTimer.Interval = TimeSpan.FromSeconds(1);
            _playbackTimer.Tick += PlaybackTimer_Tick;
        }
        return _playbackTimer;
    }

    private void PlaybackTimer_Tick(DispatcherQueueTimer sender, object args)
    {
        PrunePendingStreamRequests();
        PersistCurrentPlaybackPosition(force: false);
    }

    private void ClearActiveMediaSource()
    {
        if (_mediaPlayer is not null)
        {
            try { _mediaPlayer.Pause(); } catch { }
            try { _mediaPlayer.Source = null; } catch { }
        }
        try { _activeMediaSource?.Dispose(); } catch { }
        try { _activeAdaptiveMediaSource?.Dispose(); } catch { }
        _activeMediaSource = null;
        _activeAdaptiveMediaSource = null;
    }

    private void ShowVideoLoading(string message)
    {
        ViewerImage.Visibility = Visibility.Collapsed;
        ViewerMessagePanel.Visibility = Visibility.Visible;
        ViewerLoadingRing.Visibility = Visibility.Visible;
        ViewerLoadingRing.IsActive = true;
        ViewerMessageIcon.Visibility = Visibility.Collapsed;
        ViewerMessageText.Text = message;
        ViewerExternalFallbackBtn.Visibility = Visibility.Collapsed;
    }

    private void ShowVideoExternalFallback(string message)
    {
        ClearActiveMediaSource();
        VideoPlayer.Visibility = Visibility.Collapsed;
        ViewerImage.Visibility = Visibility.Collapsed;
        ViewerMessagePanel.Visibility = Visibility.Visible;
        ViewerLoadingRing.Visibility = Visibility.Collapsed;
        ViewerLoadingRing.IsActive = false;
        ViewerMessageIcon.Visibility = Visibility.Visible;
        ViewerMessageText.Text = message;
        ViewerExternalFallbackBtn.Visibility = Visibility.Visible;
    }

    // ── Source selection: direct stream first, HLS for hostile containers ──

    private async Task OpenPlayerMediaAsync(string fileId, StreamInfo info, int generation)
    {
        try
        {
            var hostileContainer = !string.IsNullOrWhiteSpace(info.HlsUrl);
            if (hostileContainer && info.FfmpegAvailable)
            {
                ShowVideoLoading("Preparing copy-only HLS stream...");
                if (await TryOpenHlsStreamAsync(info, generation) || generation != _playerSessionGeneration)
                {
                    return;
                }
                ShowVideoLoading("HLS playback was unavailable; trying the direct stream...");
            }
            else if (hostileContainer)
            {
                ShowVideoLoading("ffmpeg was not found; trying the direct stream as a best-effort fallback...");
            }

            if (TryOpenDirectStream(info))
            {
                return;
            }
            if (generation != _playerSessionGeneration) return;

            var reason = hostileContainer && !info.FfmpegAvailable
                ? "This container needs ffmpeg's copy-only transmuxing for reliable in-app playback, but ffmpeg was not found. Use the external-player handoff instead."
                : $"Windows could not open this {info.MimeType} stream in the in-app player. Use the external-player handoff instead.";
            ShowVideoExternalFallback(reason);
        }
        catch (Exception ex)
        {
            if (generation == _playerSessionGeneration)
            {
                ShowVideoExternalFallback($"Could not prepare in-app playback: {ex.Message}. Use the external-player handoff instead.");
            }
        }
    }

    private async Task<bool> TryOpenHlsStreamAsync(StreamInfo info, int generation)
    {
        if (string.IsNullOrWhiteSpace(info.HlsUrl)) return false;
        if (!await WaitForHlsMediaPlaylistAsync(info.HlsUrl, generation)) return false;
        if (generation != _playerSessionGeneration) return false;

        var result = await AdaptiveMediaSource.CreateFromUriAsync(new Uri(info.HlsUrl));
        if (generation != _playerSessionGeneration) return false;
        if (result.Status != AdaptiveMediaSourceCreationStatus.Success || result.MediaSource is null)
        {
            return false;
        }

        var adaptive = result.MediaSource;
        var mediaSource = MediaSource.CreateFromAdaptiveMediaSource(adaptive);
        AssignPlayerSource(mediaSource, useHls: true, info.PreviewUrl, adaptive);
        return true;
    }

    private async Task<bool> WaitForHlsMediaPlaylistAsync(string hlsUrl, int generation)
    {
        var mediaUrl = hlsUrl.Replace("master.m3u8", "media.m3u8", StringComparison.OrdinalIgnoreCase);
        for (var attempt = 0; attempt < 36; attempt++)
        {
            if (generation != _playerSessionGeneration) return false;
            try
            {
                using var response = await HlsProbeClient.GetAsync(mediaUrl, HttpCompletionOption.ResponseHeadersRead);
                if (response.IsSuccessStatusCode) return true;
                if ((int)response.StatusCode is >= 500 and not 503) return false;
            }
            catch (HttpRequestException)
            {
                // The local stream server may still be starting the transmux job.
            }
            catch (TaskCanceledException)
            {
                // Treat a short probe timeout like a transmux-still-running response.
            }
            try
            {
                await Task.Delay(500);
            }
            catch (TaskCanceledException)
            {
                return false;
            }
        }
        return false;
    }

    private bool TryOpenDirectStream(StreamInfo info)
    {
        try
        {
            var mediaSource = MediaSource.CreateFromUri(new Uri(info.Url));
            _playerDirectAttempted = true;
            AssignPlayerSource(mediaSource, useHls: false, info.PreviewUrl, adaptiveSource: null);
            return true;
        }
        catch
        {
            return false;
        }
    }

    private void AssignPlayerSource(MediaSource mediaSource, bool useHls, string? previewUrl, AdaptiveMediaSource? adaptiveSource)
    {
        var player = EnsureVideoPlayer();
        ClearActiveMediaSource();
        _activeMediaSource = mediaSource;
        _activeAdaptiveMediaSource = adaptiveSource;
        _playerUsingHls = useHls;
        _playerMediaOpened = false;

        VideoPlayer.PosterSource = null;
        if (!string.IsNullOrWhiteSpace(previewUrl))
        {
            try
            {
                VideoPlayer.PosterSource = new BitmapImage(new Uri(previewUrl));
            }
            catch
            {
                VideoPlayer.PosterSource = null;
            }
        }

        player.Source = new MediaPlaybackItem(mediaSource);
        VideoPlayer.Visibility = Visibility.Visible;
    }

    // ── Media events, resume restore, and persistence ─────────────────────

    private void Player_MediaOpened(MediaPlayer sender, object args)
    {
        DispatcherQueue.TryEnqueue(() =>
        {
            if (_playerFileId is null || _mediaPlayer != sender) return;
            _playerMediaOpened = true;
            VideoPlayer.Visibility = Visibility.Visible;
            ViewerMessagePanel.Visibility = Visibility.Collapsed;
            ViewerLoadingRing.IsActive = false;
            ViewerLoadingRing.Visibility = Visibility.Collapsed;
            ViewerExternalFallbackBtn.Visibility = Visibility.Collapsed;
            ApplyInitialResumeAndPlay();
        });
    }

    private void Player_MediaFailed(MediaPlayer sender, MediaPlayerFailedEventArgs args)
    {
        DispatcherQueue.TryEnqueue(() =>
        {
            if (_playerFileId is null || _mediaPlayer != sender) return;
            if (_playerUsingHls && !_playerDirectAttempted && _playerStreamInfo is not null)
            {
                ShowVideoLoading("HLS playback failed; trying the direct stream...");
                if (TryOpenDirectStream(_playerStreamInfo)) return;
            }

            var detail = string.IsNullOrWhiteSpace(args.ErrorMessage) ? "The media pipeline reported an unknown playback error." : args.ErrorMessage;
            ShowVideoExternalFallback($"In-app playback failed: {detail}. Use the external-player handoff instead.");
        });
    }

    private void Player_MediaEnded(MediaPlayer sender, object args)
    {
        DispatcherQueue.TryEnqueue(() => PersistCurrentPlaybackPosition(force: true));
    }

    private void Player_CurrentStateChanged(MediaPlayer sender, object args)
    {
        DispatcherQueue.TryEnqueue(() =>
        {
            if (sender.PlaybackSession.PlaybackState == MediaPlaybackState.Paused)
            {
                PersistCurrentPlaybackPosition(force: true);
            }
        });
    }

    private void ApplyInitialResumeAndPlay()
    {
        if (_mediaPlayer is null || _playerRestoreSettled) return;
        if (_playerAwaitingInitialPosition)
        {
            var generation = _playerSessionGeneration;
            _ = ApplyInitialResumeAfterPositionTimeoutAsync(generation);
            return;
        }

        var position = _pendingResumePosition;
        _pendingResumePosition = null;

        if (position is not null && position.PositionSeconds > 0)
        {
            if (ShouldAskToResume(position))
            {
                try { _mediaPlayer.Pause(); } catch { }
                var generation = _playerSessionGeneration;
                _ = PromptResumeAsync(position, generation);
                return;
            }
            TrySeekPlayer(position.PositionSeconds);
        }

        _playerRestoreSettled = true;
        try { _mediaPlayer.Play(); } catch { }
    }

    private async Task ApplyInitialResumeAfterPositionTimeoutAsync(int generation)
    {
        await Task.Delay(750);
        DispatcherQueue.TryEnqueue(() =>
        {
            if (generation != _playerSessionGeneration || _playerRestoreSettled || !_playerMediaOpened) return;
            if (!_playerAwaitingInitialPosition) return;
            _playerAwaitingInitialPosition = false;
            _pendingResumePosition ??= CachedPlaybackPosition(_playerFileId ?? string.Empty);
            ApplyInitialResumeAndPlay();
        });
    }

    private static bool ShouldAskToResume(PlaybackPositionDto position)
    {
        var nearEnd = position.DurationSeconds > 0 &&
            (position.PositionSeconds >= position.DurationSeconds * 0.95 ||
             position.DurationSeconds - position.PositionSeconds < 10.0);
        return position.PositionSeconds < 10.0 || nearEnd;
    }

    private async Task PromptResumeAsync(PlaybackPositionDto position, int generation)
    {
        if (_resumeDialogOpen)
        {
            TrySeekPlayer(position.PositionSeconds);
            _playerRestoreSettled = true;
            try { _mediaPlayer?.Play(); } catch { }
            return;
        }

        _resumeDialogOpen = true;
        try
        {
            var duration = position.DurationSeconds > 0
                ? $" of {PlaybackPositionDto.FormatTimestamp(position.DurationSeconds)}"
                : string.Empty;
            var dialog = new ContentDialog
            {
                Title = "Resume playback?",
                Content = $"You previously stopped at {PlaybackPositionDto.FormatTimestamp(position.PositionSeconds)}{duration}.",
                PrimaryButtonText = "Resume",
                CloseButtonText = "Start over",
                DefaultButton = ContentDialogButton.Primary,
                XamlRoot = Content.XamlRoot
            };
            var result = await dialog.ShowAsync();
            if (generation != _playerSessionGeneration) return;

            if (result == ContentDialogResult.Primary)
            {
                TrySeekPlayer(position.PositionSeconds);
            }
            else
            {
                TrySeekPlayer(0);
            }
            _playerRestoreSettled = true;
            try { _mediaPlayer?.Play(); } catch { }
        }
        catch
        {
            if (generation == _playerSessionGeneration)
            {
                TrySeekPlayer(position.PositionSeconds);
                _playerRestoreSettled = true;
                try { _mediaPlayer?.Play(); } catch { }
            }
        }
        finally
        {
            _resumeDialogOpen = false;
        }
    }

    private void TrySeekPlayer(double seconds)
    {
        if (_mediaPlayer is null) return;
        try
        {
            var session = _mediaPlayer.PlaybackSession;
            if (!session.CanSeek) return;
            var target = TimeSpan.FromSeconds(Math.Max(0, seconds));
            var duration = session.NaturalDuration;
            if (duration > TimeSpan.Zero && target > duration)
            {
                target = duration;
            }
            session.Position = target;
        }
        catch
        {
            // Some adaptive streams report CanSeek before seeking is actually ready.
        }
    }

    private void PersistCurrentPlaybackPosition(bool force)
    {
        if (!force && !_playerRestoreSettled) return;
        if (!_playerMediaOpened || _playerFileId is null || _currentChannel is null || _mediaPlayer is null) return;

        try
        {
            var session = _mediaPlayer.PlaybackSession;
            var position = session.Position.TotalSeconds;
            var duration = session.NaturalDuration.TotalSeconds;
            if (!double.IsFinite(position) || !double.IsFinite(duration) || duration <= 0 || position < 0) return;
            var threshold = force ? 0.5 : 4.5;
            if (_lastPersistedPositionSeconds >= 0 && Math.Abs(position - _lastPersistedPositionSeconds) < threshold) return;

            _core.SetPlaybackPosition(_currentChannel.Id, _playerFileId, position, duration);
            _lastPersistedPositionSeconds = position;
        }
        catch
        {
            // Position persistence is opportunistic and must never interrupt playback.
        }
    }

    // ── Playback-position cache and row indicators ────────────────────────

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

        if (objectId == _playerFileId && _playerAwaitingInitialPosition)
        {
            _playerAwaitingInitialPosition = false;
            _pendingResumePosition = position;
            if (_playerMediaOpened && !_playerRestoreSettled)
            {
                ApplyInitialResumeAndPlay();
            }
        }
    }
}
