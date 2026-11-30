using System.Text;
using Microsoft.UI.Xaml;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private async Task LoadTextViewerAsync(FileDto file, string streamUrl, int generation)
    {
        var cancellationToken = _viewerLoadCts?.Token ?? CancellationToken.None;
        try
        {
            ShowViewerMessage("Downloading text preview...", loading: true);
            var bytes = await DownloadViewerBytesAsync(streamUrl, TextViewerMaxBytes, cancellationToken);
            if (!ViewerLoadCurrent(generation, file.Id)) return;

            TextViewerText.Text = DecodeViewerText(bytes);
            TextViewerScroll.ChangeView(0, 0, null, true);
            HideStreamedViewerPanels();
            TextViewerPanel.Visibility = Visibility.Visible;
            ViewerMessagePanel.Visibility = Visibility.Collapsed;
            ViewerLoadingRing.IsActive = false;
        }
        catch (OperationCanceledException) { }
        catch (ViewerFileTooLargeException)
        {
            if (ViewerLoadCurrent(generation, file.Id))
            {
                ShowViewerMessage(
                    $"This text file is above the {UnadoptedDto.FormatBytes(TextViewerMaxBytes)} preview limit. Use Download or Open externally instead.",
                    loading: false);
            }
        }
        catch
        {
            if (ViewerLoadCurrent(generation, file.Id))
            {
                ShowViewerMessage("Could not open this text file. Use Download or Open externally instead.", loading: false);
            }
        }
    }

    private static string DecodeViewerText(byte[] bytes)
    {
        if (bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF)
        {
            return Encoding.UTF8.GetString(bytes, 3, bytes.Length - 3);
        }
        if (bytes.Length >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE)
        {
            return Encoding.Unicode.GetString(bytes, 2, bytes.Length - 2);
        }
        if (bytes.Length >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF)
        {
            return Encoding.BigEndianUnicode.GetString(bytes, 2, bytes.Length - 2);
        }

        var sampleLength = Math.Min(bytes.Length, 4096);
        var evenZeros = 0;
        var oddZeros = 0;
        for (var i = 0; i < sampleLength; i++)
        {
            if (bytes[i] != 0) continue;
            if ((i & 1) == 0) evenZeros++;
            else oddZeros++;
        }

        var pairs = Math.Max(1, sampleLength / 2);
        if (oddZeros > pairs / 3 && oddZeros > evenZeros * 2)
        {
            return Encoding.Unicode.GetString(bytes);
        }
        if (evenZeros > pairs / 3 && evenZeros > oddZeros * 2)
        {
            return Encoding.BigEndianUnicode.GetString(bytes);
        }
        return Encoding.UTF8.GetString(bytes);
    }

    private void ResetTextViewer()
    {
        TextViewerText.Text = string.Empty;
    }
}
