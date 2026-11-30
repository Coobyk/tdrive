using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Input;
using Windows.Media.Playback;
using Windows.System;
using WinRT.Interop;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private bool TryHandleVideoKey(KeyRoutedEventArgs e)
    {
        if (_playerFileId is null) return false;

        var handled = true;
        switch (e.Key)
        {
            case VirtualKey.Space:
                ToggleVideoPlayback();
                break;
            case VirtualKey.Left:
                SeekVideoBy(TimeSpan.FromSeconds(-5));
                break;
            case VirtualKey.Right:
                SeekVideoBy(TimeSpan.FromSeconds(5));
                break;
            case VirtualKey.Up:
                AdjustVideoVolume(0.05);
                break;
            case VirtualKey.Down:
                AdjustVideoVolume(-0.05);
                break;
            case VirtualKey.F:
                SetPlayerFullscreen(!_playerFullscreen);
                break;
            default:
                handled = false;
                break;
        }

        if (handled)
        {
            e.Handled = true;
        }
        return handled;
    }

    private void ToggleVideoPlayback()
    {
        if (_mediaPlayer is null) return;
        try
        {
            if (_mediaPlayer.PlaybackSession.PlaybackState == MediaPlaybackState.Playing)
            {
                _mediaPlayer.Pause();
            }
            else
            {
                _mediaPlayer.Play();
            }
        }
        catch
        {
            // Transport state can race source replacement while a stream is opening.
        }
    }

    private void SeekVideoBy(TimeSpan delta)
    {
        if (_mediaPlayer is null) return;
        try
        {
            var session = _mediaPlayer.PlaybackSession;
            if (!session.CanSeek) return;
            var target = session.Position + delta;
            if (target < TimeSpan.Zero) target = TimeSpan.Zero;
            if (session.NaturalDuration > TimeSpan.Zero && target > session.NaturalDuration)
            {
                target = session.NaturalDuration;
            }
            session.Position = target;
            PersistCurrentPlaybackPosition(force: true);
        }
        catch
        {
            // Seeking is best-effort while adaptive media is still initializing.
        }
    }

    private void AdjustVideoVolume(double delta)
    {
        if (_mediaPlayer is null) return;
        try
        {
            _mediaPlayer.Volume = Math.Clamp(_mediaPlayer.Volume + delta, 0.0, 1.0);
        }
        catch
        {
            // Volume is optional chrome state and should never break playback.
        }
    }

    private void ViewerFullscreen_Click(object sender, RoutedEventArgs e)
    {
        if (_viewerKind == ViewerKind.Video)
        {
            SetPlayerFullscreen(!_playerFullscreen);
        }
    }

    private void SetPlayerFullscreen(bool fullscreen)
    {
        if (_playerFullscreen == fullscreen) return;
        _playerFullscreen = fullscreen;

        ViewerHeader.Visibility = fullscreen ? Visibility.Collapsed : Visibility.Visible;
        ViewerContentBorder.Margin = fullscreen ? new Thickness(0) : new Thickness(34, 20, 34, 28);
        ViewerContentBorder.CornerRadius = new CornerRadius(fullscreen ? 0 : 10);
        ViewerContentBorder.BorderThickness = new Thickness(fullscreen ? 0 : 1);

        try
        {
            VideoPlayer.IsFullWindow = fullscreen;
        }
        catch
        {
            // Full-window rendering is an optimization; layout fullscreen still applies.
        }

        try
        {
            var hwnd = WindowNative.GetWindowHandle(this);
            var windowId = Win32Interop.GetWindowIdFromWindow(hwnd);
            var appWindow = AppWindow.GetFromWindowId(windowId);
            appWindow.SetPresenter(fullscreen ? AppWindowPresenterKind.FullScreen : AppWindowPresenterKind.Overlapped);
        }
        catch
        {
            // Some presenter transitions can be rejected while the window is closing.
        }
    }
}
