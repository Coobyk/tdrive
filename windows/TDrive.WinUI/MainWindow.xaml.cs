using System.Collections.ObjectModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics;
using Windows.Storage;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace TDrive.WinUI;

public sealed partial class MainWindow : Window
{
    private readonly NativeCore _core = new();
    private readonly ObservableCollection<DriveEntryViewModel> _visibleEntries = [];
    private readonly ObservableCollection<BreadcrumbSegment> _breadcrumbs = [];
    private readonly ObservableCollection<ChannelDto> _channels = [];
    private readonly ObservableCollection<TrashDto> _trash = [];
    private readonly ObservableCollection<UnadoptedDto> _unadopted = [];
    private readonly ObservableCollection<AccountDto> _accounts = [];
    private readonly ObservableCollection<TransferViewModel> _transfers = [];

    private readonly Dictionary<string, FolderDto> _foldersById = [];
    private readonly Dictionary<string, FileDto> _filesById = [];
    private readonly Dictionary<string, TransferViewModel> _transfersById = [];
    private readonly Dictionary<string, string> _thumbPaths = [];
    private readonly HashSet<string> _thumbRequested = [];

    private AppConfigDto? _config;
    private ChannelDto? _currentChannel;
    private string _cwd = string.Empty;
    private string _searchQuery = string.Empty;
    private bool _gridView;
    private bool _vaultConfigured;
    private bool _vaultUnlocked;
    private string _vaultHint = string.Empty;
    private string? _davUrl;
    private string? _pendingCopyText;
    private Action? _pendingInfoAction;
    private ReleaseUpdateInfo? _pendingUpdate;

    public MainWindow()
    {
        App.BootLog("MainWindow ctor enter");
        InitializeComponent();
        App.BootLog("MainWindow InitializeComponent done");

        ConfigureWindowChrome();
        App.BootLog("ConfigureWindowChrome done");

        EntriesListView.ItemsSource = _visibleEntries;
        EntriesGridView.ItemsSource = _visibleEntries;
        PathBreadcrumbs.ItemsSource = _breadcrumbs;
        DrivesListView.ItemsSource = _channels;
        TrashListView.ItemsSource = _trash;
        UnadoptedListView.ItemsSource = _unadopted;
        AccountsListView.ItemsSource = _accounts;
        TransfersListView.ItemsSource = _transfers;
        ActivityListView.ItemsSource = _activityEntries;
        SourceConnectionsListView.ItemsSource = _sourceRows;
        SourceTopicsListView.ItemsSource = _sourceTopicRows;
        SourceMediaRepeater.ItemsSource = _sourceMediaItems;
        FavoriteChips.ItemsSource = _favoriteChipItems;
        App.BootLog("ItemsSources done");
        InitializeGallery();
        App.BootLog("InitializeGallery done");
        LoadFolderStyles();
        App.BootLog("LoadFolderStyles done");
        LoadActivityEntries();
        App.BootLog("LoadActivityEntries done");
        LoadThemePreference();
        App.BootLog("LoadThemePreference done");
        UpdateSortChrome();
        UpdateSelectionActionBar();

        _core.EventReceived += OnCoreEvent;
        Closed += (_, _) =>
        {
            ShutdownVideoPlayer();
            _core.Dispose();
        };

        BootstrapCore();
        App.BootLog("BootstrapCore done — ctor end");
        _ = CheckForUpdatesOnStartupAsync();
    }

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    private void ConfigureWindowChrome()
    {
        Title = "TDrive";
        SystemBackdrop = new MicaBackdrop();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);

        var hwnd = WindowNative.GetWindowHandle(this);
        var windowId = Win32Interop.GetWindowIdFromWindow(hwnd);
        var appWindow = AppWindow.GetFromWindowId(windowId);
        var scale = Math.Max(1.0, GetDpiForWindow(hwnd) / 96.0);
        appWindow.Resize(new SizeInt32((int)Math.Round(1140 * scale), (int)Math.Round(740 * scale)));

        var icoPath = Path.Combine(AppContext.BaseDirectory, "Assets", "tdrive.ico");
        if (File.Exists(icoPath))
        {
            appWindow.SetIcon(icoPath);
            TitleBarIcon.Source = new BitmapImage(new Uri(icoPath));
        }
    }

    private void BootstrapCore()
    {
        var (ok, err) = _core.Start();
        if (!ok)
        {
            ShowInfo("Unable to start TDrive core", err ?? "Another TDrive instance may already be running.", InfoBarSeverity.Error);
            ConnectingLabel.Text = err ?? "Failed to start worker.";
            return;
        }

        var (cfg, cfgErr) = NativeCore.LoadConfig();
        if (cfgErr is not null)
        {
            ShowInfo("Configuration error", cfgErr, InfoBarSeverity.Warning);
        }

        _config = cfg;
        if (_config is null || _config.ApiId <= 0 || string.IsNullOrWhiteSpace(_config.ApiHash))
        {
            ShowOnboardingPanel(SetupPanel);
            return;
        }

        _gridView = _config.GridView;
        ApplyViewMode();
        ShowOnboardingPanel(ConnectingPanel, "Connecting to Telegram...");
        _core.SetUploadLimit(Math.Clamp(_config.UploadLimit, 1, 16));
        _core.Connect(_config.ApiId, _config.ApiHash);
        _core.ListAccounts();
    }

    private void ShowOnboardingPanel(UIElement panel, string? connectingText = null)
    {
        NavView.Visibility = Visibility.Collapsed;
        OnboardingGrid.Visibility = Visibility.Visible;
        SetupPanel.Visibility = panel == SetupPanel ? Visibility.Visible : Visibility.Collapsed;
        ConnectingPanel.Visibility = panel == ConnectingPanel ? Visibility.Visible : Visibility.Collapsed;
        AuthPhonePanel.Visibility = panel == AuthPhonePanel ? Visibility.Visible : Visibility.Collapsed;
        AuthCodePanel.Visibility = panel == AuthCodePanel ? Visibility.Visible : Visibility.Collapsed;
        AuthPasswordPanel.Visibility = panel == AuthPasswordPanel ? Visibility.Visible : Visibility.Collapsed;
        if (connectingText is not null)
        {
            ConnectingLabel.Text = connectingText;
        }
    }

    private void ShowMainShell(string navTag)
    {
        OnboardingGrid.Visibility = Visibility.Collapsed;
        NavView.Visibility = Visibility.Visible;
        foreach (var item in NavView.MenuItems.OfType<NavigationViewItem>())
        {
            if (item.Tag as string == navTag)
            {
                NavView.SelectedItem = item;
                break;
            }
        }
        SwitchPage(navTag);
    }

    private void SwitchPage(string tag)
    {
        DrivePage.Visibility = tag == "drive" ? Visibility.Visible : Visibility.Collapsed;
        MediaGalleryPage.Visibility = tag == "media" ? Visibility.Visible : Visibility.Collapsed;
        DrivesPage.Visibility = tag == "drives" ? Visibility.Visible : Visibility.Collapsed;
        SourcesPage.Visibility = tag == "sources" ? Visibility.Visible : Visibility.Collapsed;
        TrashPage.Visibility = tag == "trash" ? Visibility.Visible : Visibility.Collapsed;
        UnadoptedPage.Visibility = tag == "unadopted" ? Visibility.Visible : Visibility.Collapsed;
        BackupPage.Visibility = tag == "backup" ? Visibility.Visible : Visibility.Collapsed;
        AccountsPage.Visibility = tag == "accounts" ? Visibility.Visible : Visibility.Collapsed;
    }

    private void ShowInfo(
        string title,
        string message,
        InfoBarSeverity severity,
        string? copyText = null,
        string? actionLabel = null,
        Action? action = null)
    {
        StatusInfoBar.Title = title;
        StatusInfoBar.Message = message;
        StatusInfoBar.Severity = severity;
        _pendingCopyText = copyText;
        _pendingInfoAction = action;
        InfoBarActionBtn.Content = actionLabel ?? "Copy";
        InfoBarActionBtn.Visibility = action is not null || copyText is not null ? Visibility.Visible : Visibility.Collapsed;
        StatusInfoBar.IsOpen = true;
    }

    private void OnCoreEvent(JsonDocument doc)
    {
        DispatcherQueue.TryEnqueue(() =>
        {
            using (doc)
            {
                HandleCoreEvent(doc.RootElement);
            }
        });
    }

    private void HandleCoreEvent(JsonElement root)
    {
        if (!root.TryGetProperty("event", out var evProp)) return;
        var kind = evProp.GetString();
        TapCoreEventForActivity(root);

        switch (kind)
        {
            case "Connected":
                var authorized = root.GetProperty("authorized").GetBoolean();
                if (authorized)
                {
                    ConnectingLabel.Text = "Loading drives...";
                    _core.ListChannels();
                }
                else
                {
                    ShowOnboardingPanel(AuthPhonePanel);
                }
                break;

            case "CodeSent":
                ShowOnboardingPanel(AuthCodePanel);
                CodeBox.Focus(FocusState.Programmatic);
                break;

            case "NeedPassword":
                var hint = root.TryGetProperty("hint", out var h) ? h.GetString() : "";
                PasswordHintLabel.Text = string.IsNullOrWhiteSpace(hint)
                    ? "Enter your Telegram cloud password."
                    : $"Enter your Telegram cloud password (hint: {hint}).";
                ShowOnboardingPanel(AuthPasswordPanel);
                PasswordBox.Focus(FocusState.Programmatic);
                break;

            case "SignedIn":
                var name = root.TryGetProperty("name", out var n) ? n.GetString() : "";
                ShowInfo("Signed in", string.IsNullOrWhiteSpace(name) ? "Welcome to TDrive." : $"Signed in as {name}.", InfoBarSeverity.Success);
                ShowOnboardingPanel(ConnectingPanel, "Loading drives...");
                _core.ListAccounts();
                _core.ListChannels();
                break;

            case "Channels":
                _channels.Clear();
                if (root.TryGetProperty("channels", out var chArr))
                {
                    var list = JsonSerializer.Deserialize<List<ChannelDto>>(chArr.GetRawText()) ?? [];
                    foreach (var ch in list) _channels.Add(ch);

                    if (_currentChannel is null && _config?.LastChannelId is long lastId)
                    {
                        var match = list.FirstOrDefault(c => c.Id == lastId);
                        if (match is not null)
                        {
                            OpenChannel(match);
                            break;
                        }
                    }
                }
                if (_currentChannel is null)
                {
                    ShowMainShell("drives");
                }
                break;

            case "ChannelOpened":
                var info = JsonSerializer.Deserialize<ChannelDto>(root.GetProperty("info").GetRawText());
                var pending = root.TryGetProperty("pending_uploads", out var p) ? p.GetInt32() : 0;
                if (info is not null)
                {
                    _currentChannel = info;
                    _cwd = string.Empty;
                    _navBack.Clear();
                    _navFwd.Clear();
                    _clipboard = null;
                    PasteToolbarBtn.IsEnabled = false;
                    _thumbRequested.Clear();
                    _playbackPositionRequested.Clear();
                    ResetGallery();
                    TitleSubtitle.Text = $"· {info.Title}";
                    if (_config is not null && _config.LastChannelId != info.Id)
                    {
                        _config.LastChannelId = info.Id;
                        NativeCore.SaveConfig(_config);
                    }
                    ShowMainShell("drive");
                    RebuildVisibleEntries();
                    _core.BackupStatus();
                    if (pending > 0)
                    {
                        _core.ResumeUploads();
                        ShowInfo("Pending uploads", $"Resuming {pending} interrupted upload(s).", InfoBarSeverity.Informational);
                    }
                }
                break;

            case "Namespace":
                ApplyNamespace(root);
                break;

            case "Transfer":
                ApplyTransfer(root);
                break;

            case "ImportPlan":
                ApplyImportPlan(root);
                break;

            case "ImportProgress":
                ApplyImportProgress(root);
                break;

            case "ImportFinished":
                ApplyImportFinished(root);
                break;

            case "UploadBatch":
                ApplyUploadBatch(root);
                break;

            case "VaultState":
                _vaultConfigured = root.GetProperty("configured").GetBoolean();
                _vaultUnlocked = root.GetProperty("unlocked").GetBoolean();
                _vaultHint = root.TryGetProperty("hint", out var vh) ? (vh.GetString() ?? "") : "";
                CompleteVaultHelloEnrollmentIfNeeded();
                UpdateVaultBadge();
                break;

            case "BackupStatus":
                ApplyBackupStatus(root);
                break;

            case "SyncState":
                var active = root.GetProperty("active").GetBoolean();
                SyncRing.IsActive = active;
                SyncRing.Visibility = active ? Visibility.Visible : Visibility.Collapsed;
                break;

            case "Status":
                var msg = root.GetProperty("message").GetString() ?? "";
                if (!string.IsNullOrWhiteSpace(msg))
                {
                    ShowInfo("Status", msg, InfoBarSeverity.Informational);
                }
                break;

            case "Error":
                var ctx = root.TryGetProperty("context", out var c) ? c.GetString() : "Error";
                var errMsg = root.TryGetProperty("message", out var m) ? m.GetString() : "Unknown error";
                if (ctx == "import") NotifyImportPlanError(errMsg ?? "Unknown import error");
                ShowInfo($"Error ({ctx})", errMsg ?? "", InfoBarSeverity.Error);
                break;

            case "InviteLink":
                var link = root.GetProperty("link").GetString() ?? "";
                if (_activeSharingView is not null)
                {
                    _activeSharingView.SetInviteLink(link);
                }
                else
                {
                    ShowInfo("Invite link", link, InfoBarSeverity.Success, copyText: link);
                }
                break;

            case "JoinRequests":
                HandleJoinRequestsEvent(root);
                break;

            case "ShareActionResult":
                HandleShareActionResultEvent(root);
                break;

            case "GalleryPage":
                HandleGalleryPageEvent(root);
                break;

            case "ThumbnailFailed":
                // Failed thumbnails stay absent; the id remains in _thumbRequested
                // so a deterministic failure is not re-requested every rebuild.
                break;

            case "ThumbnailReady":
                var tid = root.GetProperty("file_id").GetString() ?? "";
                var tpath = root.GetProperty("path").GetString() ?? "";
                if (!string.IsNullOrEmpty(tid) && File.Exists(tpath))
                {
                    _thumbPaths[tid] = tpath;
                    var vm = _visibleEntries.FirstOrDefault(e => e.Id == tid);
                    if (vm is not null)
                    {
                        vm.Thumbnail = new BitmapImage(new Uri(tpath));
                    }
                    HandleGalleryThumbnailReady(tid, tpath);
                }
                break;

            case "PreviewReady":
                var ppath = root.GetProperty("path").GetString() ?? "";
                var pid = root.GetProperty("file_id").GetString() ?? "";
                if (File.Exists(ppath))
                {
                    HandleViewerPreviewReady(pid, ppath);
                }
                break;

            case "PreviewFailed":
                var failedPreviewId = root.GetProperty("file_id").GetString() ?? "";
                HandleViewerPreviewFailed(failedPreviewId);
                break;

            case "StreamUrl":
                HandleStreamUrlEvent(root);
                break;

            case "PlaybackPosition":
                HandlePlaybackPositionEvent(root);
                break;

            case "SourceCandidates":
                HandleSourceCandidates(root);
                break;

            case "SourcesList":
                HandleSourcesList(root);
                break;

            case "SourceConnected":
                HandleSourceConnected(root);
                break;

            case "SourceDisconnected":
                HandleSourceDisconnected(root);
                break;

            case "SourceOrganization":
                HandleSourceOrganization(root);
                break;

            case "SourceMediaPage":
                HandleSourceMediaPage(root);
                break;

            case "SourceTopicPage":
                HandleSourceTopicPage(root);
                break;

            case "SourceStreamUrl":
                HandleSourceStreamUrl(root);
                break;

            case "SourceSaveDone":
                var savedPath = root.TryGetProperty("path", out var sp) ? sp.GetString() : "";
                ShowInfo("Saved to Drive", savedPath ?? "The media was copied into the current drive.", InfoBarSeverity.Success);
                break;

            case "DavUrl":
                _davUrl = root.GetProperty("url").GetString();
                break;

            case "MountState":
                ApplyMountState(root);
                break;

            case "OptimizePlan":
                var dead = root.GetProperty("dead").GetInt32();
                var scanned = root.GetProperty("scanned").GetInt32();
                _ = ShowOptimizeDialogAsync(dead, scanned);
                break;

            case "Accounts":
                _accounts.Clear();
                var activeId = root.TryGetProperty("active", out var a) && a.ValueKind == JsonValueKind.String
                    ? a.GetString()
                    : null;
                if (activeId != _activeAccountId)
                {
                    _activeAccountId = activeId;
                    LoadFolderStyles();
                    LoadActivityEntries();
                    LoadThemePreference();
                    RebuildVisibleEntries();
                }
                if (root.TryGetProperty("accounts", out var accArr))
                {
                    var list = JsonSerializer.Deserialize<List<AccountDto>>(accArr.GetRawText()) ?? [];
                    foreach (var acc in list)
                    {
                        acc.IsActive = acc.Id == activeId;
                        _accounts.Add(acc);
                    }
                }
                break;

            case "SignedOut":
                _currentChannel = null;
                _cwd = string.Empty;
                TitleSubtitle.Text = string.Empty;
                ShowOnboardingPanel(AuthPhonePanel);
                break;
        }
    }

    private void ApplyNamespace(JsonElement root)
    {
        _foldersById.Clear();
        _filesById.Clear();
        _trash.Clear();
        _unadopted.Clear();

        if (root.TryGetProperty("folders", out var fArr))
        {
            foreach (var f in JsonSerializer.Deserialize<List<FolderDto>>(fArr.GetRawText()) ?? [])
            {
                _foldersById[f.Id] = f;
            }
        }
        if (root.TryGetProperty("files", out var fileArr))
        {
            foreach (var f in JsonSerializer.Deserialize<List<FileDto>>(fileArr.GetRawText()) ?? [])
            {
                _filesById[f.Id] = f;
            }
        }
        if (root.TryGetProperty("trash", out var tArr))
        {
            foreach (var t in JsonSerializer.Deserialize<List<TrashDto>>(tArr.GetRawText()) ?? [])
            {
                _trash.Add(t);
            }
        }
        if (root.TryGetProperty("unadopted", out var uArr))
        {
            foreach (var u in JsonSerializer.Deserialize<List<UnadoptedDto>>(uArr.GetRawText()) ?? [])
            {
                _unadopted.Add(u);
            }
        }

        if (!string.IsNullOrEmpty(_cwd) && (!_foldersById.TryGetValue(_cwd, out var cur) || cur.Tombstoned))
        {
            _cwd = string.Empty;
        }

        RebuildVisibleEntries();
        HandleGalleryNamespaceUpdated();
    }

    private void ApplyTransfer(JsonElement root)
    {
        var id = root.GetProperty("id").GetString() ?? "";
        var label = root.GetProperty("label").GetString() ?? "";
        var sent = root.GetProperty("sent").GetInt64();
        var total = root.GetProperty("total").GetInt64();
        var state = root.GetProperty("state").GetString() ?? "active";

        var suppressBatchRow = IsKnownBatchUploadTransfer(id);
        TransferViewModel? vm = null;
        var wasDone = false;
        if (suppressBatchRow)
        {
            if (_transfersById.Remove(id, out var batchRow)) _transfers.Remove(batchRow);
        }
        else
        {
            if (!_transfersById.TryGetValue(id, out vm))
            {
                vm = new TransferViewModel { Id = id };
                _transfersById[id] = vm;
                _transfers.Insert(0, vm);
            }
            wasDone = vm.State is "done" or "failed";
            vm.Label = label;
            vm.Sent = sent;
            vm.Total = total;
            vm.State = state;
        }

        if (state == "done" && id.StartsWith("up:", StringComparison.Ordinal) && _countedDoneUploads.Add(id))
        {
            _uploadsDone++;
        }
        if (!suppressBatchRow && !wasDone && (state is "done" or "failed"))
        {
            _ = FadeCompletedTransferAsync(id);
        }
        TrackImportTransfer(id, label, state, total);
        UpdateTransfersHeader();
    }

    private void UpdateVaultBadge()
    {
        if (!_vaultConfigured)
        {
            VaultNavItem.Content = "Encrypt drive";
            VaultActionBtn.Label = "Enable encryption";
        }
        else if (_vaultUnlocked)
        {
            VaultNavItem.Content = "Vault unlocked";
            VaultActionBtn.Label = "Lock vault";
        }
        else
        {
            VaultNavItem.Content = "Vault locked";
            VaultActionBtn.Label = "Unlock vault";
        }
    }

    private void RebuildVisibleEntries()
    {
        RebuildBreadcrumbs();
        ReconcilePendingOpsAfterNamespace();
        RebuildFavoriteChips();

        var q = _searchQuery.Trim();
        var globalSearch = q.Length > 0;
        bool Matches(string name) => string.IsNullOrEmpty(q) || name.Contains(q, StringComparison.OrdinalIgnoreCase);

        var folderQuery = _foldersById.Values
            .Where(f => !f.Tombstoned && (globalSearch || f.Parent == _cwd))
            .Where(f => Matches(f.Name));
        folderQuery = _sortAscending
            ? folderQuery.OrderBy(f => f.Name, StringComparer.OrdinalIgnoreCase)
            : folderQuery.OrderByDescending(f => f.Name, StringComparer.OrdinalIgnoreCase);

        var folders = folderQuery.Select(f =>
        {
            var vm = new DriveEntryViewModel
            {
                Id = f.Id,
                Name = f.Name,
                Parent = f.Parent,
                ParentPath = globalSearch ? GetFolderPath(f.Parent) : string.Empty,
                IsFolder = true
            };
            ApplyFolderCosmetics(vm);
            return vm;
        });

        var filesQuery = _filesById.Values
            .Where(f => !f.Tombstoned && (globalSearch || f.Parent == _cwd))
            .Where(f => Matches(f.Name));

        filesQuery = (_sortKey, _sortAscending) switch
        {
            (EntrySortKey.Size, true) => filesQuery.OrderBy(f => f.LogicalSize).ThenBy(f => f.Name, StringComparer.OrdinalIgnoreCase),
            (EntrySortKey.Size, false) => filesQuery.OrderByDescending(f => f.LogicalSize).ThenBy(f => f.Name, StringComparer.OrdinalIgnoreCase),
            (EntrySortKey.Date, true) => filesQuery.OrderBy(f => f.UploadTime).ThenBy(f => f.Name, StringComparer.OrdinalIgnoreCase),
            (EntrySortKey.Date, false) => filesQuery.OrderByDescending(f => f.UploadTime).ThenBy(f => f.Name, StringComparer.OrdinalIgnoreCase),
            (_, true) => filesQuery.OrderBy(f => f.Name, StringComparer.OrdinalIgnoreCase),
            _ => filesQuery.OrderByDescending(f => f.Name, StringComparer.OrdinalIgnoreCase)
        };

        var files = filesQuery.Select(f =>
        {
            var vm = CreateFileViewModel(f, globalSearch ? GetFolderPath(f.Parent) : string.Empty);
            if (f.IsVideo)
            {
                vm.PlaybackPosition = CachedPlaybackPosition(f.Id);
                RequestPlaybackPositionIfNeeded(f.Id);
            }
            if (_thumbPaths.TryGetValue(f.Id, out var path) && File.Exists(path))
            {
                vm.Thumbnail = new BitmapImage(new Uri(path));
            }
            else if ((f.HasThumb || f.IsImage) && _thumbRequested.Add(f.Id))
            {
                _core.FetchThumbnail(f.Id);
            }
            return vm;
        });

        _visibleEntries.Clear();
        foreach (var item in folders) _visibleEntries.Add(item);
        foreach (var item in files) _visibleEntries.Add(item);
        RefreshCutAndPendingVisuals();

        var folderCount = _visibleEntries.Count(e => e.IsFolder);
        var fileCount = _visibleEntries.Count - folderCount;
        var totalBytes = _visibleEntries.Where(e => !e.IsFolder).Sum(e => e.LogicalSize);
        var scope = globalSearch ? "whole drive" : "this folder";
        FolderStatsLabel.Text = $"{folderCount} folder(s) · {fileCount} file(s) · {UnadoptedDto.FormatBytes(totalBytes)} · {scope}";

        EmptyFolderPanel.Visibility = _visibleEntries.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        UpFolderBtn.IsEnabled = !string.IsNullOrEmpty(_cwd);
        UpdateSelectionActionBar();
    }

    private void RebuildBreadcrumbs()
    {
        var chain = new List<BreadcrumbSegment>();
        var cursor = _cwd;
        var guard = 0;
        while (!string.IsNullOrEmpty(cursor) && guard++ < 64 && _foldersById.TryGetValue(cursor, out var folder))
        {
            chain.Add(new BreadcrumbSegment { Id = folder.Id, Name = folder.Name });
            cursor = folder.Parent;
        }
        chain.Add(new BreadcrumbSegment { Id = string.Empty, Name = _currentChannel?.Title ?? "My Drive" });
        chain.Reverse();

        _breadcrumbs.Clear();
        foreach (var seg in chain) _breadcrumbs.Add(seg);
    }

    private void OpenChannel(ChannelDto ch)
    {
        _currentChannel = ch;
        _core.OpenChannel(ch);
    }

    private void ApplyViewMode()
    {
        GridToggleBtn.IsChecked = _gridView;
        EntriesListView.Visibility = _gridView ? Visibility.Collapsed : Visibility.Visible;
        EntriesGridView.Visibility = _gridView ? Visibility.Visible : Visibility.Collapsed;
    }

    private IReadOnlyList<DriveEntryViewModel> SelectedEntries()
    {
        var source = _gridView ? EntriesGridView.SelectedItems : EntriesListView.SelectedItems;
        return source.OfType<DriveEntryViewModel>().ToList();
    }

    // ── Onboarding handlers ───────────────────────────────────────────────

    private void SaveSetup_Click(object sender, RoutedEventArgs e)
    {
        if (!int.TryParse(ApiIdBox.Text.Trim(), out var apiId) || apiId <= 0)
        {
            ShowInfo("Invalid API ID", "API ID must be a positive integer from my.telegram.org.", InfoBarSeverity.Warning);
            return;
        }
        var apiHash = ApiHashBox.Text.Trim();
        if (string.IsNullOrWhiteSpace(apiHash))
        {
            ShowInfo("Missing API Hash", "Enter your Telegram API Hash.", InfoBarSeverity.Warning);
            return;
        }

        _config = new AppConfigDto { ApiId = apiId, ApiHash = apiHash, UploadLimit = 3 };
        var (ok, err) = NativeCore.SaveConfig(_config);
        if (!ok)
        {
            ShowInfo("Could not save config", err ?? "Unknown error", InfoBarSeverity.Error);
            return;
        }
        ShowOnboardingPanel(ConnectingPanel, "Connecting to Telegram...");
        _core.Connect(apiId, apiHash);
    }

    private void SetupBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Enter) SaveSetup_Click(sender, e);
    }

    private void RequestCode_Click(object sender, RoutedEventArgs e)
    {
        var phone = PhoneBox.Text.Trim();
        if (string.IsNullOrEmpty(phone)) return;
        ShowOnboardingPanel(ConnectingPanel, "Sending verification code...");
        _core.RequestCode(phone);
    }

    private void PhoneBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Enter) RequestCode_Click(sender, e);
    }

    private void SubmitCode_Click(object sender, RoutedEventArgs e)
    {
        var code = CodeBox.Text.Trim();
        if (string.IsNullOrEmpty(code)) return;
        ShowOnboardingPanel(ConnectingPanel, "Verifying login code...");
        _core.SubmitCode(code);
    }

    private void CodeBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Enter) SubmitCode_Click(sender, e);
    }

    private void SubmitPassword_Click(object sender, RoutedEventArgs e)
    {
        var pw = PasswordBox.Password;
        if (string.IsNullOrEmpty(pw)) return;
        ShowOnboardingPanel(ConnectingPanel, "Checking cloud password...");
        _core.SubmitPassword(pw);
    }

    private void PasswordBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Enter) SubmitPassword_Click(sender, e);
    }

    // ── Navigation & toolbar handlers ─────────────────────────────────────

    private void NavView_SelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        if (args.SelectedItem is not NavigationViewItem item) return;
        var tag = item.Tag as string ?? "drive";
        switch (tag)
        {
            case "vault":
                _ = HandleVaultActionAsync();
                RestoreDriveNavSelection();
                break;
            case "settings":
                _ = ShowSettingsDialogAsync();
                RestoreDriveNavSelection();
                break;
            case "backup":
                EnsureBackupUi();
                _core.BackupStatus();
                SwitchPage("backup");
                break;
            case "media":
                SwitchPage("media");
                EnsureGalleryLoaded();
                break;
            case "accounts":
                _core.ListAccounts();
                SwitchPage("accounts");
                break;
            case "drives":
                _core.ListChannels();
                SwitchPage("drives");
                break;
            case "sources":
                _core.SourcesList();
                SwitchPage("sources");
                break;
            default:
                SwitchPage(tag);
                break;
        }
    }

    private void RestoreDriveNavSelection()
    {
        var targetTag = _currentChannel is not null ? "drive" : "drives";
        foreach (var item in NavView.MenuItems.OfType<NavigationViewItem>())
        {
            if (item.Tag as string == targetTag)
            {
                NavView.SelectedItem = item;
                break;
            }
        }
    }

    private void InfoBarActionBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_pendingInfoAction is not null)
        {
            var action = _pendingInfoAction;
            _pendingInfoAction = null;
            InfoBarActionBtn.Visibility = Visibility.Collapsed;
            action();
            return;
        }
        if (string.IsNullOrEmpty(_pendingCopyText)) return;
        var dp = new DataPackage();
        dp.SetText(_pendingCopyText);
        Clipboard.SetContent(dp);
    }

    private void PathBreadcrumbs_ItemClicked(BreadcrumbBar sender, BreadcrumbBarItemClickedEventArgs args)
    {
        if (args.Item is BreadcrumbSegment seg)
        {
            NavigateToFolder(seg.Id);
        }
    }

    private void UpFolder_Click(object sender, RoutedEventArgs e) => GoUpOneFolder();

    private void SearchBox_TextChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        _searchQuery = sender.Text;
        RebuildVisibleEntries();
    }

    private void ToggleView_Click(object sender, RoutedEventArgs e)
    {
        _gridView = GridToggleBtn.IsChecked == true;
        ApplyViewMode();
        if (_config is not null)
        {
            _config.GridView = _gridView;
            NativeCore.SaveConfig(_config);
        }
    }

    private void Sync_Click(object sender, RoutedEventArgs e) => _core.Sync();
    private void OptimizeDrive_Click(object sender, RoutedEventArgs e) => _core.OptimizeDrive();
    private void ResumeUploads_Click(object sender, RoutedEventArgs e) => _core.ResumeUploads();
    private void VaultAction_Click(object sender, RoutedEventArgs e) => _ = HandleVaultActionAsync();

    // ── File / Folder pickers & Drag-and-Drop ─────────────────────────────

    private async void UploadFiles_Click(object sender, RoutedEventArgs e) => await PickFilesForReviewAsync();

    private async void UploadFolder_Click(object sender, RoutedEventArgs e) => await PickFolderForReviewAsync();

    private void DrivePage_DragOver(object sender, DragEventArgs e)
    {
        if (!_remoteDragActive && _currentChannel is not null && e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = "Upload to TDrive";
        }
        else if (_remoteDragActive)
        {
            e.AcceptedOperation = DataPackageOperation.None;
        }
    }

    private async void DrivePage_Drop(object sender, DragEventArgs e)
    {
        if (_currentChannel is null || !e.DataView.Contains(StandardDataFormats.StorageItems)) return;
        var items = await e.DataView.GetStorageItemsAsync();
        var paths = items.Select(i => i.Path).Where(p => !string.IsNullOrEmpty(p)).ToList();
        if (paths.Count > 0)
        {
            await ShowUploadReviewAsync(paths);
        }
    }

    // ── Entry interaction (double click & context menu) ───────────────────

    private void Entries_DoubleTapped(object sender, DoubleTappedRoutedEventArgs e)
    {
        var item = SelectedEntries().FirstOrDefault();
        if (item is not null) OpenEntry(item);
    }

    private void Entries_RightTapped(object sender, RightTappedRoutedEventArgs e)
    {
        if (sender is not FrameworkElement anchor) return;
        var point = e.GetPosition(anchor);
        if ((e.OriginalSource as FrameworkElement)?.DataContext is DriveEntryViewModel clicked)
        {
            var selected = SelectedEntries();
            if (!selected.Any(s => s.Id == clicked.Id))
            {
                if (_gridView) EntriesGridView.SelectedItem = clicked;
                else EntriesListView.SelectedItem = clicked;
            }
        }

        var targets = SelectedEntries();
        if (targets.Count == 0)
        {
            ShowEmptySpaceContextMenu(anchor, point);
            return;
        }
        ShowEntryContextMenu(anchor, point, targets);
        e.Handled = true;
    }

    private async Task DownloadEntryAsync(DriveEntryViewModel entry)
    {
        var hwnd = WindowNative.GetWindowHandle(this);
        var windowId = Win32Interop.GetWindowIdFromWindow(hwnd);
        var picker = new Microsoft.Windows.Storage.Pickers.FileSavePicker(windowId)
        {
            SuggestedFileName = entry.Name
        };
        var ext = Path.GetExtension(entry.Name);
        picker.FileTypeChoices.Add("File", [string.IsNullOrEmpty(ext) ? "." : ext]);

        var configuredDir = _config?.DownloadDir;
        if (string.IsNullOrWhiteSpace(configuredDir) || !Directory.Exists(configuredDir))
        {
            configuredDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), "Downloads");
        }
        if (Directory.Exists(configuredDir))
        {
            picker.SuggestedFolder = configuredDir;
        }

        var dest = await picker.PickSaveFileAsync();
        if (dest is null || string.IsNullOrWhiteSpace(dest.Path)) return;
        if (_config is not null)
        {
            var dir = Path.GetDirectoryName(dest.Path);
            if (!string.IsNullOrEmpty(dir) && _config.DownloadDir != dir)
            {
                _config.DownloadDir = dir;
                NativeCore.SaveConfig(_config);
            }
        }
        _core.Download(entry.Id, dest.Path);
    }

    // ── Dialogs ───────────────────────────────────────────────────────────

    private async void NewFolder_Click(object sender, RoutedEventArgs e)
    {
        var box = new TextBox { Header = "Folder name", PlaceholderText = "New folder" };
        var dialog = new ContentDialog
        {
            Title = "Create folder",
            Content = box,
            PrimaryButtonText = "Create",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrWhiteSpace(box.Text))
        {
            _core.Mkdir(_cwd, box.Text.Trim());
        }
    }

    private async Task ShowRenameDialogAsync(DriveEntryViewModel entry)
    {
        var box = new TextBox { Header = "New name", Text = entry.Name };
        var dialog = new ContentDialog
        {
            Title = "Rename",
            Content = box,
            PrimaryButtonText = "Rename",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrWhiteSpace(box.Text))
        {
            var newName = box.Text.Trim();
            _core.Rename(entry.Id, newName);
            MarkPending([entry.Id], PendingOpKind.Rename, expectedName: newName);
        }
    }

    private async Task ShowMoveOrCopyDialogAsync(IReadOnlyList<DriveEntryViewModel> entries, bool isCopy)
    {
        var destinations = LegalDestinationsFor(entries);
        if (destinations.Count <= 1 && entries.Any(e => e.IsFolder))
        {
            ShowInfo("No legal destination", "A folder cannot be moved or copied into itself or one of its descendants.", InfoBarSeverity.Warning);
            return;
        }

        var combo = new ComboBox
        {
            Header = "Destination folder",
            ItemsSource = destinations,
            SelectedIndex = 0,
            HorizontalAlignment = HorizontalAlignment.Stretch
        };
        var stack = new StackPanel { Spacing = 8, MinWidth = 390 };
        stack.Children.Add(new TextBlock
        {
            Text = "Folders already inside the selection are hidden to prevent move/copy cycles.",
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap
        });
        stack.Children.Add(combo);
        var dialog = new ContentDialog
        {
            Title = isCopy ? $"Copy {entries.Count} item(s)" : $"Move {entries.Count} item(s)",
            Content = stack,
            PrimaryButtonText = isCopy ? "Copy" : "Move",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && combo.SelectedItem is BreadcrumbSegment dest)
        {
            var ids = entries.Select(x => x.Id).ToList();
            foreach (var entry in entries)
            {
                if (!CanDropInto(dest.Id, [entry.Id])) continue;
                if (isCopy) _core.Copy(entry.Id, dest.Id);
                else _core.Move(entry.Id, dest.Id);
            }
            MarkPending(ids, isCopy ? PendingOpKind.Copy : PendingOpKind.Move, dest.Id);
            ClearEntrySelection();
        }
    }

    private async Task ShowDeleteConfirmAsync(IReadOnlyList<DriveEntryViewModel> entries)
    {
        var label = entries.Count == 1 ? $"\"{entries[0].Name}\"" : $"{entries.Count} items";
        var dialog = new ContentDialog
        {
            Title = "Move to Trash?",
            Content = $"Move {label} to Trash? You can restore them later from the Trash tab.",
            PrimaryButtonText = "Move to Trash",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            var ids = entries.Select(x => x.Id).ToList();
            foreach (var entry in entries) _core.Delete(entry.Id);
            MarkPending(ids, PendingOpKind.Delete);
            ClearEntrySelection();
        }
    }

    private async Task ShowOptimizeDialogAsync(int dead, int scanned)
    {
        if (dead == 0)
        {
            ShowInfo("Drive is clean", $"Scanned {scanned} channel message(s); no orphaned messages found.", InfoBarSeverity.Success);
            return;
        }
        var dialog = new ContentDialog
        {
            Title = "Optimize drive",
            Content = $"Scanned {scanned} messages and found {dead} obsolete/orphaned message(s). Permanently delete them from Telegram?",
            PrimaryButtonText = "Delete dead messages",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            _core.OptimizeApply();
        }
    }

    private async Task ShowSettingsDialogAsync()
    {
        var limitBox = new NumberBox
        {
            Header = "Max concurrent uploads (1–16)",
            Minimum = 1,
            Maximum = 16,
            Value = _config?.UploadLimit ?? 3,
            SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline
        };

        var autoUpdateToggle = new ToggleSwitch
        {
            Header = "Automatic updates",
            OnContent = "Check GitHub Releases on startup",
            OffContent = "Manual check only",
            IsOn = _config?.AutoCheckUpdates ?? true
        };

        var updateStatusText = new TextBlock
        {
            Text = $"Installed version: v{AutoUpdater.CurrentVersion()} ({(AutoUpdater.IsInstalledCopy() ? "Installed" : "Portable")})",
            FontSize = 12
        };

        var checkBtn = new Button { Content = "Check for updates now" };
        var stack = new StackPanel { Spacing = 12 };
        stack.Children.Add(limitBox);
        stack.Children.Add(autoUpdateToggle);
        stack.Children.Add(new TextBlock
        {
            Text = "Theme palette",
            FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
            Margin = new Thickness(0, 4, 0, 0)
        });
        stack.Children.Add(new TextBlock
        {
            Text = "Selecting a palette previews it immediately. Save keeps it for this account on this machine.",
            FontSize = 12,
            TextWrapping = TextWrapping.Wrap
        });
        stack.Children.Add(BuildThemePalettePicker());
        stack.Children.Add(updateStatusText);
        stack.Children.Add(checkBtn);
        if (!string.IsNullOrEmpty(_davUrl))
        {
            var davBox = new TextBox
            {
                Header = "Local WebDAV URL",
                Text = _davUrl,
                IsReadOnly = true
            };
            var copyDav = new Button { Content = "Copy WebDAV URL", HorizontalAlignment = HorizontalAlignment.Left };
            copyDav.Click += (_, _) =>
            {
                var dp = new DataPackage();
                dp.SetText(_davUrl);
                Clipboard.SetContent(dp);
                copyDav.Content = "Copied";
            };
            stack.Children.Add(new TextBlock
            {
                Text = "TDrive exposes the open drive through this local WebDAV endpoint while the app is running. Use it in a file manager or WebDAV client; copy the URL exactly as shown.",
                FontSize = 12,
                TextWrapping = TextWrapping.Wrap
            });
            stack.Children.Add(davBox);
            stack.Children.Add(copyDav);
        }

        var dialog = new ContentDialog
        {
            Title = "Settings",
            Content = new ScrollViewer
            {
                Content = stack,
                MaxHeight = 620,
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto
            },
            PrimaryButtonText = "Save",
            CloseButtonText = "Close",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };

        ReleaseUpdateInfo? foundInDialog = null;
        checkBtn.Click += async (_, _) =>
        {
            checkBtn.IsEnabled = false;
            updateStatusText.Text = "Checking GitHub Releases...";
            try
            {
                var upd = await AutoUpdater.CheckForUpdateAsync();
                if (upd is null)
                {
                    updateStatusText.Text = $"You are up to date (v{AutoUpdater.CurrentVersion()}).";
                }
                else
                {
                    foundInDialog = upd;
                    _pendingUpdate = upd;
                    ShowUpdateBanner(upd);
                    updateStatusText.Text = $"Update available: v{upd.Version}";
                    dialog.Hide();
                }
            }
            catch (Exception ex)
            {
                updateStatusText.Text = $"Update check failed: {ex.Message}";
            }
            finally
            {
                checkBtn.IsEnabled = true;
            }
        };

        var result = await dialog.ShowAsync();
        if (result == ContentDialogResult.Primary)
        {
            SaveThemePreference();
            if (_config is not null)
            {
                var n = Math.Clamp((int)Math.Round(limitBox.Value), 1, 16);
                _config.UploadLimit = n;
                _config.AutoCheckUpdates = autoUpdateToggle.IsOn;
                NativeCore.SaveConfig(_config);
                _core.SetUploadLimit(n);
            }
        }
        else if (_activeThemePaletteId != _savedThemePaletteId)
        {
            ApplyThemePalette(_savedThemePaletteId);
        }

        if (foundInDialog is not null)
        {
            await PromptAndInstallUpdateAsync(foundInDialog);
        }
    }

    // ── Auto-updater ──────────────────────────────────────────────────────

    private async Task CheckForUpdatesOnStartupAsync()
    {
        if (_config is not null && !_config.AutoCheckUpdates) return;
        try
        {
            await Task.Delay(2000);
            var update = await AutoUpdater.CheckForUpdateAsync();
            if (update is not null)
            {
                _pendingUpdate = update;
                ShowUpdateBanner(update);
            }
        }
        catch
        {
            // Silent on startup when offline or rate-limited.
        }
    }

    private void ShowUpdateBanner(ReleaseUpdateInfo update)
    {
        UpdateInfoBar.Title = $"Update available: TDrive v{update.Version}";
        UpdateInfoBar.Message = $"You are currently running v{AutoUpdater.CurrentVersion()}.";
        UpdateInfoBar.IsOpen = true;
    }

    private async void UpdateNowBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_pendingUpdate is not null)
        {
            await PromptAndInstallUpdateAsync(_pendingUpdate);
        }
    }

    private async Task PromptAndInstallUpdateAsync(ReleaseUpdateInfo update)
    {
        if (update.Asset is null)
        {
            Process.Start(new ProcessStartInfo(update.HtmlUrl) { UseShellExecute = true });
            return;
        }

        var statusLabel = new TextBlock
        {
            Text = $"Download and install TDrive v{update.Version} ({UnadoptedDto.FormatBytes(update.Asset.Size)})?",
            TextWrapping = TextWrapping.Wrap
        };
        var progressBar = new ProgressBar
        {
            Minimum = 0,
            Maximum = 100,
            Visibility = Visibility.Collapsed
        };
        var notesBox = new TextBox
        {
            Text = string.IsNullOrWhiteSpace(update.ReleaseNotes) ? "No release notes provided." : update.ReleaseNotes.Trim(),
            IsReadOnly = true,
            AcceptsReturn = true,
            TextWrapping = TextWrapping.Wrap,
            MaxHeight = 160,
            Visibility = string.IsNullOrWhiteSpace(update.ReleaseNotes) ? Visibility.Collapsed : Visibility.Visible
        };

        var stack = new StackPanel { Spacing = 10, MinWidth = 380 };
        stack.Children.Add(statusLabel);
        stack.Children.Add(progressBar);
        stack.Children.Add(notesBox);

        using var cts = new CancellationTokenSource();
        var dialog = new ContentDialog
        {
            Title = $"Update to v{update.Version}",
            Content = stack,
            PrimaryButtonText = "Download & restart",
            CloseButtonText = "Later",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };

        dialog.PrimaryButtonClick += async (s, args) =>
        {
            var deferral = args.GetDeferral();
            try
            {
                s.IsPrimaryButtonEnabled = false;
                s.CloseButtonText = "Cancel";
                progressBar.Visibility = Visibility.Visible;
                progressBar.IsIndeterminate = false;
                statusLabel.Text = $"Downloading {update.Asset.Name}...";

                var progress = new Progress<(long Downloaded, long Total)>(p =>
                {
                    if (p.Total > 0)
                    {
                        progressBar.Value = Math.Clamp(p.Downloaded * 100.0 / p.Total, 0, 100);
                        statusLabel.Text = $"Downloading {UnadoptedDto.FormatBytes(p.Downloaded)} / {UnadoptedDto.FormatBytes(p.Total)}...";
                    }
                });

                var path = await AutoUpdater.DownloadUpdateAsync(update, progress, cts.Token);
                statusLabel.Text = "Applying update and restarting...";
                _core.Dispose();
                AutoUpdater.LaunchInstallerAndRelaunch(path, update);
                Application.Current.Exit();
            }
            catch (OperationCanceledException)
            {
                args.Cancel = false;
            }
            catch (Exception ex)
            {
                args.Cancel = true;
                s.IsPrimaryButtonEnabled = true;
                s.CloseButtonText = "Later";
                progressBar.Visibility = Visibility.Collapsed;
                statusLabel.Text = $"Update failed: {ex.Message}";
            }
            finally
            {
                deferral.Complete();
            }
        };

        dialog.CloseButtonClick += (_, _) => cts.Cancel();
        await dialog.ShowAsync();
    }

    // ── Drives, Trash, Unadopted, Accounts, Transfers handlers ────────────

    private void DrivesListView_ItemClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is ChannelDto ch) OpenChannel(ch);
    }

    private void RefreshDrives_Click(object sender, RoutedEventArgs e) => _core.ListChannels();

    private async void CreatePersonalDrive_Click(object sender, RoutedEventArgs e)
    {
        var box = new TextBox { Header = "Drive title", PlaceholderText = "My TDrive" };
        var dialog = new ContentDialog
        {
            Title = "Create personal drive",
            Content = box,
            PrimaryButtonText = "Create",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrWhiteSpace(box.Text))
        {
            _core.CreateChannel(box.Text.Trim());
        }
    }

    private async void CreateSharedDrive_Click(object sender, RoutedEventArgs e)
    {
        var box = new TextBox { Header = "Shared drive title", PlaceholderText = "Team Drive" };
        var approvalToggle = new ToggleSwitch
        {
            Header = "Require approval for new members",
            OnContent = "Admins approve join requests",
            OffContent = "Anyone with the link can join",
            IsOn = true
        };
        var stack = new StackPanel { Spacing = 12 };
        stack.Children.Add(box);
        stack.Children.Add(approvalToggle);
        var dialog = new ContentDialog
        {
            Title = "Create shared drive",
            Content = stack,
            PrimaryButtonText = "Create",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrWhiteSpace(box.Text))
        {
            _core.CreateSharedChannel(box.Text.Trim(), approvalToggle.IsOn);
        }
    }

    private async void JoinInvite_Click(object sender, RoutedEventArgs e)
    {
        var box = new TextBox { Header = "Telegram invite link", PlaceholderText = "https://t.me/+..." };
        var dialog = new ContentDialog
        {
            Title = "Join shared drive",
            Content = box,
            PrimaryButtonText = "Join",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrWhiteSpace(box.Text))
        {
            _core.JoinInvite(box.Text.Trim());
        }
    }

    private async void EmptyTrash_Click(object sender, RoutedEventArgs e)
    {
        var dialog = new ContentDialog
        {
            Title = "Empty Trash?",
            Content = "Permanently remove all items currently in Trash? This cannot be undone.",
            PrimaryButtonText = "Empty Trash",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary) _core.EmptyTrash();
    }

    private void RestoreTrashItem_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.Restore(id);
    }

    private void PurgeTrashItem_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.Purge(id);
    }

    private void AdoptItem_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: long msgId }) _core.Adopt(msgId, _cwd);
    }

    private void AddAccount_Click(object sender, RoutedEventArgs e)
    {
        if (ViewerOverlay.Visibility == Visibility.Visible) CloseViewer();
        _currentChannel = null;
        _core.AddAccount();
        ShowOnboardingPanel(AuthPhonePanel);
    }

    private void SignOut_Click(object sender, RoutedEventArgs e)
    {
        if (ViewerOverlay.Visibility == Visibility.Visible) CloseViewer();
        ShutdownVideoPlayer();
        _core.SignOut();
    }

    private void SwitchAccount_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id })
        {
            if (ViewerOverlay.Visibility == Visibility.Visible) CloseViewer();
            _currentChannel = null;
            ShowOnboardingPanel(ConnectingPanel, "Switching account...");
            _core.SwitchAccount(id);
        }
    }

    private void RemoveAccount_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.RemoveAccount(id);
    }

    private void PauseTransfer_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.PauseTransfer(id);
    }

    private void ResumeTransfer_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.ResumeTransfer(id);
    }

    private void CancelTransfer_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.CancelTransfer(id);
    }

    private void ClearFinishedTransfers_Click(object sender, RoutedEventArgs e)
    {
        var finished = _transfers.Where(t => t.State is "done" or "failed").ToList();
        foreach (var item in finished)
        {
            _transfers.Remove(item);
            _transfersById.Remove(item.Id);
        }
        var finishedBatches = _uploadBatches.Where(b => b.IsTerminal).ToList();
        foreach (var batch in finishedBatches)
        {
            _uploadBatches.Remove(batch);
            _uploadBatchesById.Remove(batch.Id);
        }
        UpdateTransfersHeader();
    }
}
