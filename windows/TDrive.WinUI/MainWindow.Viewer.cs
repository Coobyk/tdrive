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
        _viewerKind = file.IsImage ? ViewerKind.Image : file.IsVideo ? ViewerKind.Video : ViewerKind.Other;
        _viewerZoom = 1.0;
        ResetViewerTransform();
        ViewerOverlay.Visibility = Visibility.Visible;
        ViewerImage.Source = null;
        ViewerImage.Visibility = Visibility.Collapsed;
        ViewerMessagePanel.Visibility = Visibility.Visible;
        ViewerExternalFallbackBtn.Visibility = Visibility.Collapsed;
        ViewerLoadingRing.Visibility = _viewerKind == ViewerKind.Other && !file.HasPreview ? Visibility.Collapsed : Visibility.Visible;
        ViewerLoadingRing.IsActive = ViewerLoadingRing.Visibility == Visibility.Visible;
        ViewerMessageIcon.Visibility = _viewerKind == ViewerKind.Other ? Visibility.Visible : Visibility.Collapsed;
        ViewerMessageText.Text = _viewerKind switch
        {
            ViewerKind.Image => "Loading image preview...",
            ViewerKind.Video => "Preparing video stream...",
            _ => "No inline preview is available for this file type. Use Download or Details below."
        };
        UpdateViewerChrome();

        if (_viewerKind == ViewerKind.Video)
        {
            BeginVideoPlayback(fileId);
        }
        else if (_viewerKind == ViewerKind.Image || file.HasPreview)
        {
            _core.FetchPreview(fileId);
        }
    }

    private void UpdateViewerChrome()
    {
        if (_viewerFileId is null || !_filesById.TryGetValue(_viewerFileId, out var file)) return;
        ViewerTitleText.Text = file.Name;
        ViewerSubtitleText.Text = $"{GetFolderPath(file.Parent)} · {UnadoptedDto.FormatBytes(file.LogicalSize)} · zoom {_viewerZoom:0.##}×";
        ViewerZoomLabel.Content = $"{_viewerZoom * 100:0}%";
        ViewerStreamBtn.Visibility = _viewerKind == ViewerKind.Video ? Visibility.Visible : Visibility.Collapsed;
        ViewerFullscreenBtn.Visibility = _viewerKind == ViewerKind.Video ? Visibility.Visible : Visibility.Collapsed;
        var imageControls = _viewerKind == ViewerKind.Image ? Visibility.Visible : Visibility.Collapsed;
        ViewerZoomLabel.Visibility = imageControls;
        UpdateViewerNavButtons();
    }

    private void UpdateViewerNavButtons()
    {
        var siblings = ViewableSiblings();
        ViewerPrevBtn.IsEnabled = siblings.Count > 1;
        ViewerNextBtn.IsEnabled = siblings.Count > 1 || (_viewerScopeIds is not null && !_galleryEnd);
    }

    private List<FileDto> ViewableSiblings()
    {
        if (_viewerFileId is null || !_filesById.TryGetValue(_viewerFileId, out var current)) return [];
        if (_viewerScopeIds is not null)
        {
            return _viewerScopeIds
                .Select(id => _filesById.TryGetValue(id, out var file) ? file : null)
                .OfType<FileDto>()
                .Where(f => !f.Tombstoned && (f.IsImage || f.IsVideo || f.HasPreview))
                .ToList();
        }
        return _filesById.Values
            .Where(f => !f.Tombstoned && f.Parent == current.Parent && (f.IsImage || f.IsVideo || f.HasPreview))
            .OrderBy(f => f.Name, StringComparer.OrdinalIgnoreCase)
            .ToList();
    }

    private void HandleViewerPreviewReady(string fileId, string path)
    {
        if (_viewerFileId != fileId || !File.Exists(path)) return;
        try
        {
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
        ViewerLoadingRing.IsActive = false;
        ViewerLoadingRing.Visibility = Visibility.Collapsed;
        ViewerMessageIcon.Visibility = Visibility.Visible;
        ViewerMessagePanel.Visibility = Visibility.Visible;
        ViewerMessageText.Text = _viewerKind == ViewerKind.Video
            ? "Could not load a preview frame. You can still play this video in an external player."
            : "Could not load an inline preview. You can download the file or inspect its details instead.";
    }

    private void CloseViewer()
    {
        EndVideoSession(savePosition: true);
        ViewerOverlay.Visibility = Visibility.Collapsed;
        ViewerImage.Source = null;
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
        ViewerScaleTransform.ScaleX = _viewerZoom;
        ViewerScaleTransform.ScaleY = _viewerZoom;
        if (_viewerZoom == 1.0)
        {
            ViewerTranslateTransform.X = 0;
            ViewerTranslateTransform.Y = 0;
        }
        UpdateViewerChrome();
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
        if (_playerFileId == _viewerFileId && _playerStreamInfo is not null)
        {
            OpenExternalStream(_playerStreamInfo);
        }
        else
        {
            QueueStreamRequest(_viewerFileId, StreamRequestPurpose.ExternalHandoff);
        }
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
