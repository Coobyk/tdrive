using Microsoft.UI.Dispatching;
using Windows.Media.Core;
using Windows.Media.Playback;
using Windows.Media.Streaming.Adaptive;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private enum StreamRequestPurpose
    {
        InAppPlayer,
        ExternalHandoff,
        InlineViewer
    }

    private sealed class PendingStreamRequest
    {
        public string FileId { get; init; } = string.Empty;
        public string FileName { get; init; } = string.Empty;
        public StreamRequestPurpose Purpose { get; init; }
        public DateTimeOffset CreatedAt { get; init; }
        public bool Completed { get; set; }
    }

    private sealed class StreamInfo
    {
        public string Url { get; init; } = string.Empty;
        public string? HlsUrl { get; init; }
        public string? PreviewUrl { get; init; }
        public string MimeType { get; init; } = string.Empty;
        public bool FfmpegAvailable { get; init; }
    }

    private static readonly TimeSpan StreamRequestTimeout = TimeSpan.FromSeconds(15);
    private static readonly HttpClient HlsProbeClient = new() { Timeout = TimeSpan.FromSeconds(3) };

    private readonly Dictionary<string, PlaybackPositionDto> _playbackPositions = [];
    private readonly HashSet<string> _playbackPositionRequested = [];
    private readonly List<PendingStreamRequest> _pendingStreamRequests = [];

    private MediaPlayer? _mediaPlayer;
    private MediaSource? _activeMediaSource;
    private AdaptiveMediaSource? _activeAdaptiveMediaSource;
    private DispatcherQueueTimer? _playbackTimer;
    private StreamInfo? _playerStreamInfo;
    private PlaybackPositionDto? _pendingResumePosition;
    private string? _playerFileId;
    private int _playerSessionGeneration;
    private double _lastPersistedPositionSeconds = -1;
    private bool _playerAwaitingInitialPosition;
    private bool _playerDirectAttempted;
    private bool _playerFullscreen;
    private bool _playerMediaOpened;
    private bool _playerRestoreSettled;
    private bool _playerUsingHls;
    private bool _resumeDialogOpen;
}
