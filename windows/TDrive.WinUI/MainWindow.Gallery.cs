using System.Collections.ObjectModel;
using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private const int GalleryPageSize = 128;

    private readonly ObservableCollection<GalleryGroupViewModel> _galleryGroups = [];
    private readonly HashSet<string> _galleryIds = [];
    private readonly CollectionViewSource _galleryViewSource = new();
    private ScrollViewer? _galleryScrollViewer;
    private bool _galleryScrollHooked;
    private string _galleryFilter = "all";
    private string? _galleryNextCursor;
    private string? _galleryActiveRequestId;
    private int _galleryRequestSerial;
    private int _galleryTotal;
    private bool _galleryLoading;
    private bool _galleryEnd;
    private bool _galleryDirty = true;
    private bool _galleryFingerprintValid;
    private long _galleryMediaFingerprint;
    private DispatcherTimer? _galleryRefreshTimer;

    private void InitializeGallery()
    {
        _galleryViewSource.IsSourceGrouped = true;
        _galleryViewSource.Source = _galleryGroups;
        GalleryGridView.ItemsSource = _galleryViewSource.View;
        UpdateGalleryFilterChrome();
        UpdateGalleryStatus();
    }

    private void ResetGallery()
    {
        _galleryGroups.Clear();
        _galleryIds.Clear();
        _galleryNextCursor = null;
        _galleryTotal = 0;
        _galleryEnd = false;
        _galleryLoading = false;
        _galleryActiveRequestId = null;
        _galleryDirty = true;
        _galleryRequestSerial++;
        UpdateGalleryStatus();
    }

    private void RefreshGallery()
    {
        ResetGallery();
        _galleryDirty = false;
        RequestNextGalleryPage();
    }

    private void EnsureGalleryLoaded()
    {
        if (_galleryDirty && !_galleryLoading)
        {
            RefreshGallery();
        }
    }

    private void HandleGalleryNamespaceUpdated()
    {
        // Rendition bookkeeping refreshes the namespace frequently while thumbnails
        // are materialized. Only media membership/order-affecting fields invalidate
        // the gallery, and bursts are coalesced so an initial sync does not reset
        // the visible grid once per projection event.
        var fingerprint = GalleryMediaFingerprint();
        if (_galleryFingerprintValid && fingerprint == _galleryMediaFingerprint) return;
        _galleryFingerprintValid = true;
        _galleryMediaFingerprint = fingerprint;
        _galleryDirty = true;
        if (MediaGalleryPage.Visibility != Visibility.Visible) return;

        _galleryRefreshTimer ??= new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(700) };
        _galleryRefreshTimer.Tick -= GalleryRefreshTimer_Tick;
        _galleryRefreshTimer.Tick += GalleryRefreshTimer_Tick;
        _galleryRefreshTimer.Stop();
        _galleryRefreshTimer.Start();
    }

    private void GalleryRefreshTimer_Tick(object? sender, object e)
    {
        _galleryRefreshTimer?.Stop();
        if (_galleryDirty && MediaGalleryPage.Visibility == Visibility.Visible)
        {
            RefreshGallery();
        }
    }

    private long GalleryMediaFingerprint()
    {
        var count = 0L;
        var mixed = 0L;
        foreach (var file in _filesById.Values)
        {
            if (!file.IsImage && !file.IsVideo) continue;
            count++;
            unchecked
            {
                var itemHash = (long)file.Id.GetHashCode();
                itemHash ^= file.UploadTime * 31L;
                itemHash ^= file.MsgId * 131L;
                itemHash ^= (long)file.Parent.GetHashCode() * 1021L;
                if (file.Tombstoned) itemHash ^= 0x5bd1e995;
                mixed ^= itemHash;
            }
        }
        return count ^ (mixed * 39L);
    }

    private void RequestNextGalleryPage()
    {
        if (_currentChannel is null)
        {
            _galleryEnd = true;
            UpdateGalleryStatus();
            return;
        }
        if (_galleryLoading || _galleryEnd) return;
        _galleryLoading = true;
        var requestId = $"gallery-{++_galleryRequestSerial}-{_galleryFilter}";
        _galleryActiveRequestId = requestId;
        UpdateGalleryStatus();
        _core.FetchGalleryPage(requestId, _galleryFilter, _galleryNextCursor, GalleryPageSize);
    }

    private void HandleGalleryPageEvent(JsonElement root)
    {
        var requestId = root.TryGetProperty("request_id", out var idEl) ? idEl.GetString() : null;
        if (requestId != _galleryActiveRequestId || !root.TryGetProperty("page", out var pageEl))
        {
            return;
        }

        var page = JsonSerializer.Deserialize<GalleryPageDto>(pageEl.GetRawText());
        _galleryLoading = false;
        if (page is null || page.Filter != _galleryFilter)
        {
            UpdateGalleryStatus();
            return;
        }

        _galleryTotal = page.Total;
        _galleryNextCursor = page.NextCursor;
        _galleryEnd = string.IsNullOrEmpty(page.NextCursor);
        foreach (var media in page.Items)
        {
            if (!_galleryIds.Add(media.File.Id)) continue;
            var file = _filesById.TryGetValue(media.File.Id, out var existing)
                ? existing
                : media.ToFileDto();
            var vm = CreateFileViewModel(file, media.ParentPath);
            GalleryGroupFor(file).Add(vm);
        }
        if (_viewerScopeIds is not null && ViewerOverlay.Visibility == Visibility.Visible)
        {
            _viewerScopeIds = GalleryItemsInOrder().Select(item => item.Id).ToList();
            UpdateViewerNavButtons();
        }
        UpdateGalleryStatus();

        // Keep the first viewport filled without waiting for a scroll gesture;
        // subsequent pages are still driven by the virtualized ScrollViewer.
        if (!_galleryEnd && _galleryScrollViewer is not null && _galleryScrollViewer.ExtentHeight <= _galleryScrollViewer.ViewportHeight + 320)
        {
            RequestNextGalleryPage();
        }
    }

    private GalleryGroupViewModel GalleryGroupFor(FileDto file)
    {
        string key;
        string title;
        if (file.UploadTime > 0)
        {
            var date = DateTimeOffset.FromUnixTimeSeconds(file.UploadTime).ToLocalTime();
            key = date.ToString("yyyy-MM");
            title = date.ToString("MMMM yyyy");
        }
        else
        {
            key = "unknown";
            title = "Unknown date";
        }

        var existing = _galleryGroups.FirstOrDefault(g => g.Key == key);
        if (existing is not null) return existing;
        var group = new GalleryGroupViewModel { Key = key, Title = title };
        _galleryGroups.Add(group);
        return group;
    }

    private IEnumerable<DriveEntryViewModel> GalleryItemsInOrder() =>
        _galleryGroups.SelectMany(g => g);

    private void UpdateGalleryStatus()
    {
        var loaded = _galleryIds.Count;
        GalleryStatsLabel.Text = _galleryTotal > 0
            ? $"{loaded} of {_galleryTotal} media item(s)"
            : loaded > 0 ? $"{loaded} media item(s)" : string.Empty;
        GalleryLoadingRing.IsActive = _galleryLoading;
        GalleryLoadingRing.Visibility = _galleryLoading ? Visibility.Visible : Visibility.Collapsed;
        GalleryEmptyPanel.Visibility = !_galleryLoading && loaded == 0 && _galleryEnd
            ? Visibility.Visible
            : Visibility.Collapsed;
    }

    private void UpdateGalleryFilterChrome()
    {
        GalleryFilterAll.IsChecked = _galleryFilter == "all";
        GalleryFilterPhotos.IsChecked = _galleryFilter == "photos";
        GalleryFilterVideos.IsChecked = _galleryFilter == "videos";
    }

    private void GalleryFilter_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not ToggleButton { Tag: string filter } || filter == _galleryFilter)
        {
            UpdateGalleryFilterChrome();
            return;
        }
        _galleryFilter = filter;
        UpdateGalleryFilterChrome();
        RefreshGallery();
    }

    private void GalleryRefresh_Click(object sender, RoutedEventArgs e) => RefreshGallery();

    private void GalleryGridView_Loaded(object sender, RoutedEventArgs e)
    {
        if (_galleryScrollHooked) return;
        _galleryScrollHooked = true;
        _galleryScrollViewer = FindDescendant<ScrollViewer>(GalleryGridView);
        if (_galleryScrollViewer is not null)
        {
            _galleryScrollViewer.ViewChanged += GalleryScrollViewer_ViewChanged;
        }
    }

    private void GalleryScrollViewer_ViewChanged(object? sender, ScrollViewerViewChangedEventArgs e)
    {
        if (_galleryScrollViewer is null) return;
        if (_galleryScrollViewer.VerticalOffset + _galleryScrollViewer.ViewportHeight >= _galleryScrollViewer.ExtentHeight - 520)
        {
            RequestNextGalleryPage();
        }
    }

    private static T? FindDescendant<T>(DependencyObject root) where T : DependencyObject
    {
        var count = VisualTreeHelper.GetChildrenCount(root);
        for (var i = 0; i < count; i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            if (child is T match) return match;
            var nested = FindDescendant<T>(child);
            if (nested is not null) return nested;
        }
        return null;
    }

    private void GalleryGridView_ContainerContentChanging(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.Item is DriveEntryViewModel vm)
        {
            EnsureGalleryThumbnail(vm);
        }
    }

    private void EnsureGalleryThumbnail(DriveEntryViewModel vm)
    {
        if (vm.Thumbnail is not null || vm.IsFolder) return;
        if (_thumbPaths.TryGetValue(vm.Id, out var path) && File.Exists(path))
        {
            vm.Thumbnail = new BitmapImage(new Uri(path));
        }
        else if ((vm.HasThumb || vm.IsImage) && _thumbRequested.Add(vm.Id))
        {
            _core.FetchThumbnail(vm.Id);
        }
    }

    private void HandleGalleryThumbnailReady(string fileId, string path)
    {
        foreach (var vm in GalleryItemsInOrder().Where(item => item.Id == fileId))
        {
            vm.Thumbnail = new BitmapImage(new Uri(path));
        }
    }

    private void GalleryItem_Click(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is not DriveEntryViewModel item) return;
        if (item.IsImage || item.IsVideo || item.HasPreview)
        {
            OpenViewerInGalleryScope(item.Id);
        }
        else
        {
            _ = DownloadEntryAsync(item);
        }
    }

    private void OpenViewerInGalleryScope(string fileId)
    {
        _viewerScopeIds = GalleryItemsInOrder().Select(item => item.Id).ToList();
        OpenViewerCore(fileId);
    }
}
