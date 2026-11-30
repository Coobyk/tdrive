using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.System;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private List<string>? _viewerScopeIds;

    private DriveEntryViewModel CreateFileViewModel(FileDto file, string parentPath = "") => new()
    {
        Id = file.Id,
        Name = file.Name,
        Parent = file.Parent,
        ParentPath = parentPath,
        IsFolder = false,
        LogicalSize = file.LogicalSize,
        StoredSize = file.Size,
        UploadTime = file.UploadTime,
        Encrypted = file.Encrypted,
        HasThumb = file.HasThumb,
        HasPreview = file.HasPreview,
        IsImage = file.IsImage,
        IsVideo = file.IsVideo,
        PartCount = file.PartCount
    };

    private void OpenViewer(string fileId)
    {
        _viewerScopeIds = null;
        OpenViewerCore(fileId);
    }

    private void OpenViewerCore(string fileId)
    {
        EndVideoSession(savePosition: true);
        if (!_filesById.TryGetValue(fileId, out var file) || file.Tombstoned) return;
        _viewerFileId = fileId;
        _viewerKind = ResolveViewerKind(file);
        _viewerZoom = 1.0;
        ResetViewerTransform();
        BeginViewerLoad();
        ViewerOverlay.Visibility = Visibility.Visible;
        ResetViewerContentForOpen();
        UpdateViewerChrome();

        if (_viewerKind == ViewerKind.Video)
        {
            BeginVideoPlayback(fileId);
            return;
        }

        var useStoredPreview = _viewerKind == ViewerKind.Image ||
            (_viewerKind == ViewerKind.Other && file.HasPreview);
        if (useStoredPreview)
        {
            ShowViewerMessage(_viewerKind == ViewerKind.Image
                ? "Loading image preview..."
                : "Loading file preview...", loading: true);
            _core.FetchPreview(fileId);
            return;
        }

        if (IsStreamedDocumentKind(_viewerKind))
        {
            if (!TryValidateInlineViewerSize(file, _viewerKind)) return;
            ShowViewerMessage(_viewerKind switch
            {
                ViewerKind.Pdf => "Preparing PDF stream...",
                ViewerKind.Audio => "Preparing audio stream...",
                ViewerKind.Markdown => "Preparing Markdown preview...",
                _ => "Preparing text preview..."
            }, loading: true);
            RequestInlineStream(fileId);
            return;
        }

        ShowViewerMessage("Inspecting file type...", loading: true);
        RequestInlineStream(fileId);
    }

    private void UpdateViewerChrome()
    {
        if (_viewerFileId is null || !_filesById.TryGetValue(_viewerFileId, out var file)) return;
        ViewerTitleText.Text = file.Name;
        var kindLabel = _viewerKind switch
        {
            ViewerKind.Image => "Image",
            ViewerKind.Video => "Video",
            ViewerKind.Pdf => "PDF",
            ViewerKind.Text => "Text",
            ViewerKind.Markdown => "Markdown",
            ViewerKind.Audio => "Audio",
            _ => "File"
        };
        var zoomText = _viewerKind is ViewerKind.Image or ViewerKind.Pdf ? $" · zoom {_viewerZoom:0.##}×" : string.Empty;
        ViewerSubtitleText.Text = $"{GetFolderPath(file.Parent)} · {kindLabel} · {UnadoptedDto.FormatBytes(file.LogicalSize)}{zoomText}";
        ViewerZoomLabel.Content = $"{_viewerZoom * 100:0}%";
        ViewerStreamBtn.Content = _viewerKind is ViewerKind.Video or ViewerKind.Audio ? "Play externally" : "Open externally";
        ViewerStreamBtn.Visibility = Visibility.Visible;
        ViewerStreamBtn.IsEnabled = !_viewerInlineStreamPending;
        ViewerFullscreenBtn.Visibility = _viewerKind == ViewerKind.Video ? Visibility.Visible : Visibility.Collapsed;
        var zoomControls = _viewerKind is ViewerKind.Image or ViewerKind.Pdf ? Visibility.Visible : Visibility.Collapsed;
        ViewerZoomOutBtn.Visibility = zoomControls;
        ViewerZoomLabel.Visibility = zoomControls;
        ViewerZoomInBtn.Visibility = zoomControls;
        UpdateViewerNavButtons();
    }

    private void UpdateViewerNavButtons()
    {
        var siblings = ViewableSiblings();
        var hasSiblings = siblings.Count > 1;
        var canFetchNextGalleryPage = _viewerScopeIds is not null && !_galleryEnd;
        ViewerPrevBtn.IsEnabled = hasSiblings;
        ViewerNextBtn.IsEnabled = hasSiblings || canFetchNextGalleryPage;
        AudioPrevBtn.IsEnabled = hasSiblings;
        AudioNextBtn.IsEnabled = hasSiblings || canFetchNextGalleryPage;
    }

    private List<FileDto> ViewableSiblings()
    {
        if (_viewerFileId is null || !_filesById.TryGetValue(_viewerFileId, out var current)) return [];
        if (_viewerScopeIds is not null)
        {
            return _viewerScopeIds
                .Select(id => _filesById.TryGetValue(id, out var file) ? file : null)
                .OfType<FileDto>()
                .Where(f => !f.Tombstoned && CanOpenInViewer(f))
                .ToList();
        }
        return _filesById.Values
            .Where(f => !f.Tombstoned && f.Parent == current.Parent && CanOpenInViewer(f))
            .OrderBy(f => f.Name, StringComparer.OrdinalIgnoreCase)
            .ToList();
    }

    private void HandleViewerPreviewReady(string fileId, string path)
    {
        if (_viewerFileId != fileId || !File.Exists(path)) return;
        try
        {
            HideStreamedViewerPanels();
            ViewerImage.Source = new BitmapImage(new Uri(path));
            ViewerImage.Visibility = Visibility.Visible;
            ViewerMessagePanel.Visibility = Visibility.Collapsed;
            ViewerLoadingRing.IsActive = false;
        }
        catch
        {
            HandleViewerPreviewFailed(fileId);
        }
    }

    private void HandleViewerPreviewFailed(string fileId)
    {
        if (_viewerFileId != fileId) return;
        if (_viewerKind == ViewerKind.Other)
        {
            ShowViewerMessage("Inspecting file type...", loading: true);
            RequestInlineStream(fileId);
            return;
        }
        ShowViewerMessage(_viewerKind == ViewerKind.Video
            ? "Could not load a preview frame. You can still play this video in an external player."
            : "Could not load an inline preview. You can download the file or inspect its details instead.", loading: false);
    }

    private void CloseViewer()
    {
        EndVideoSession(savePosition: true);
        CancelViewerLoad();
        ViewerOverlay.Visibility = Visibility.Collapsed;
        ResetPdfViewer();
        ResetTextViewer();
        ResetMarkdownViewer();
        ResetAudioViewer();
        HideStreamedViewerPanels();
        _viewerStreamUrl = null;
        _viewerInlineStreamPending = false;
        ViewerImage.Source = null;
        ViewerImage.Visibility = Visibility.Collapsed;
        _viewerFileId = null;
        _viewerScopeIds = null;
        _viewerPanning = false;
    }

    private void ResetViewerTransform()
    {
        ViewerScaleTransform.ScaleX = 1.0;
        ViewerScaleTransform.ScaleY = 1.0;
        ViewerTranslateTransform.X = 0;
        ViewerTranslateTransform.Y = 0;
    }

    private void SetViewerZoom(double zoom)
    {
        _viewerZoom = Math.Clamp(zoom, 0.25, 8.0);
        if (_viewerKind == ViewerKind.Image)
        {
            ViewerScaleTransform.ScaleX = _viewerZoom;
            ViewerScaleTransform.ScaleY = _viewerZoom;
            if (_viewerZoom == 1.0)
            {
                ViewerTranslateTransform.X = 0;
                ViewerTranslateTransform.Y = 0;
            }
        }
        UpdateViewerChrome();
        if (_viewerKind == ViewerKind.Pdf && _viewerFileId is not null)
        {
            _ = RenderPdfPageAsync(_viewerLoadGeneration);
        }
    }

    private bool TryHandleViewerKey(KeyRoutedEventArgs e)
    {
        if (_viewerKind == ViewerKind.Video && !IsCtrlDown() && TryHandleVideoKey(e))
        {
            return true;
        }

        var handled = true;
        switch (e.Key)
        {
            case VirtualKey.Escape:
                if (_playerFullscreen) SetPlayerFullscreen(false);
                else CloseViewer();
                break;
            case VirtualKey.Left:
                ViewerStep(-1);
                break;
            case VirtualKey.Right:
                ViewerStep(1);
                break;
            case VirtualKey.PageUp when _viewerKind == ViewerKind.Pdf:
                ShowPdfPage(-1);
                break;
            case VirtualKey.PageDown when _viewerKind == ViewerKind.Pdf:
                ShowPdfPage(1);
                break;
            case VirtualKey.Add:
                SetViewerZoom(_viewerZoom * 1.25);
                break;
            case VirtualKey.Subtract:
                SetViewerZoom(_viewerZoom / 1.25);
                break;
            case VirtualKey.Number0:
                SetViewerZoom(1.0);
                break;
            default:
                handled = false;
                break;
        }
        e.Handled = handled;
        return handled;
    }

    private void ViewerStep(int direction)
    {
        var siblings = ViewableSiblings();
        if (siblings.Count == 0 || _viewerFileId is null) return;
        var index = siblings.FindIndex(f => f.Id == _viewerFileId);
        if (index < 0) return;
        if (direction > 0 && index == siblings.Count - 1 && _viewerScopeIds is not null && !_galleryEnd)
        {
            RequestNextGalleryPage();
            return;
        }
        var next = siblings[(index + direction + siblings.Count) % siblings.Count];
        OpenViewerCore(next.Id);
    }

    private void ViewerPrev_Click(object sender, RoutedEventArgs e) => ViewerStep(-1);
    private void ViewerNext_Click(object sender, RoutedEventArgs e) => ViewerStep(1);
    private void ViewerClose_Click(object sender, RoutedEventArgs e) => CloseViewer();
    private void ViewerZoomIn_Click(object sender, RoutedEventArgs e) => SetViewerZoom(_viewerZoom * 1.25);
    private void ViewerZoomOut_Click(object sender, RoutedEventArgs e) => SetViewerZoom(_viewerZoom / 1.25);
    private void ViewerZoomReset_Click(object sender, RoutedEventArgs e) => SetViewerZoom(1.0);

    private void ViewerDownload_Click(object sender, RoutedEventArgs e)
    {
        if (_viewerFileId is not null && _filesById.TryGetValue(_viewerFileId, out var file))
        {
            _ = DownloadEntryAsync(CreateFileViewModel(file, GetFolderPath(file.Parent)));
        }
    }

    private void ViewerStream_Click(object sender, RoutedEventArgs e)
    {
        if (_viewerFileId is null) return;
        if (_viewerKind == ViewerKind.Video && _playerFileId == _viewerFileId && _playerStreamInfo is not null)
        {
            OpenExternalStream(_playerStreamInfo);
            return;
        }
        if (!string.IsNullOrEmpty(_viewerStreamUrl))
        {
            OpenStreamExternally(_viewerStreamUrl);
            return;
        }
        if (!_viewerInlineStreamPending) RequestExternalStream(_viewerFileId);
    }

    private void ViewerDetails_Click(object sender, RoutedEventArgs e)
    {
        if (_viewerFileId is not null && _filesById.TryGetValue(_viewerFileId, out var file))
        {
            _ = ShowPropertiesDialogAsync(CreateFileViewModel(file, GetFolderPath(file.Parent)));
        }
    }

    private void ViewerSurface_PointerPressed(object sender, PointerRoutedEventArgs e)
    {
        if (ViewerImage.Visibility != Visibility.Visible) return;
        _viewerPanning = true;
        _viewerPanStart = e.GetCurrentPoint(ViewerPanSurface).Position;
        _viewerPanStartX = ViewerTranslateTransform.X;
        _viewerPanStartY = ViewerTranslateTransform.Y;
        ViewerPanSurface.CapturePointer(e.Pointer);
    }

    private void ViewerSurface_PointerMoved(object sender, PointerRoutedEventArgs e)
    {
        if (!_viewerPanning) return;
        var point = e.GetCurrentPoint(ViewerPanSurface);
        if (!point.Properties.IsLeftButtonPressed)
        {
            _viewerPanning = false;
            return;
        }
        ViewerTranslateTransform.X = _viewerPanStartX + point.Position.X - _viewerPanStart.X;
        ViewerTranslateTransform.Y = _viewerPanStartY + point.Position.Y - _viewerPanStart.Y;
    }

    private void ViewerSurface_PointerReleased(object sender, PointerRoutedEventArgs e)
    {
        _viewerPanning = false;
        ViewerPanSurface.ReleasePointerCapture(e.Pointer);
    }
}
