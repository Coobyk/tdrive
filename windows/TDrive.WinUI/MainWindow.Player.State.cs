namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private readonly Dictionary<string, PlaybackPositionDto> _playbackPositions = [];
    private readonly HashSet<string> _playbackPositionRequested = [];
}
