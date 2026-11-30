using System.Collections.ObjectModel;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private enum EntrySortKey
    {
        Name,
        Size,
        Date
    }

    private enum PendingOpKind
    {
        Move,
        Copy,
        Delete,
        Rename
    }

    private sealed class PendingOpState
    {
        public PendingOpKind Kind { get; init; }
        public string Dest { get; init; } = string.Empty;
        public string ExpectedName { get; init; } = string.Empty;
        public DateTimeOffset Deadline { get; init; }
    }

    private sealed class EntryClipboardState
    {
        public List<string> Ids { get; init; } = [];
        public bool Cut { get; init; }
    }

    private enum UploadPlanMode
    {
        JustUpload,
        NewFolder,
        Archive
    }

    private enum ViewerKind
    {
        Image,
        Video,
        Pdf,
        Text,
        Markdown,
        Audio,
        Other
    }

    private const string InternalDragPrefix = "TDRIVE-REMOTE-ENTRIES:";

    private readonly ObservableCollection<BreadcrumbSegment> _favoriteChipItems = [];
    private readonly Dictionary<string, PendingOpState> _pendingOps = [];
    private readonly HashSet<string> _countedDoneUploads = [];
    private readonly List<string> _navBack = [];
    private readonly List<string> _navFwd = [];

    private Dictionary<string, FolderStyleDto> _folderStyles = [];
    private string? _activeAccountId;
    private EntryClipboardState? _clipboard;
    private EntrySortKey _sortKey = EntrySortKey.Name;
    private bool _sortAscending = true;
    private bool _remoteDragActive;
    private List<string> _draggedEntryIds = [];
    private int _expectedUploads;
    private int _uploadsDone;

    private string? _viewerFileId;
    private ViewerKind _viewerKind = ViewerKind.Other;
    private double _viewerZoom = 1.0;
    private bool _viewerPanning;
    private Windows.Foundation.Point _viewerPanStart;
    private double _viewerPanStartX;
    private double _viewerPanStartY;
}
