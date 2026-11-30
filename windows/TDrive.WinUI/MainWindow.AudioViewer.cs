using Microsoft.UI.Xaml;
using Windows.Media.Core;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private void ShowAudioViewer(FileDto file, string streamUrl, string mimeType)
    {
        try
        {
            AudioTitleText.Text = file.Name;
            AudioSubtitleText.Text = string.IsNullOrWhiteSpace(mimeType)
                ? "Streaming audio from TDrive"
                : $"Streaming audio · {mimeType.Split(';', 2)[0]}";
            AudioPlayerElement.Source = MediaSource.CreateFromUri(new Uri(streamUrl));
            HideStreamedViewerPanels();
            AudioViewerPanel.Visibility = Visibility.Visible;
            ViewerMessagePanel.Visibility = Visibility.Collapsed;
            ViewerLoadingRing.IsActive = false;
        }
        catch
        {
            ShowViewerMessage("Could not open this audio stream. Use Download or Open externally instead.", loading: false);
        }
    }

    private void ResetAudioViewer()
    {
        try
        {
            AudioPlayerElement.MediaPlayer.Pause();
            AudioPlayerElement.Source = null;
        }
        catch { }
        AudioTitleText.Text = string.Empty;
        AudioSubtitleText.Text = "Ready to stream";
    }

    private void AudioPrev_Click(object sender, RoutedEventArgs e) => ViewerStep(-1);
    private void AudioNext_Click(object sender, RoutedEventArgs e) => ViewerStep(1);
}
