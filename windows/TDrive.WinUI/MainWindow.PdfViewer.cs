using System.Runtime.InteropServices.WindowsRuntime;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Data.Pdf;
using Windows.Storage.Streams;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private PdfDocument? _pdfDocument;
    private InMemoryRandomAccessStream? _pdfStream;
    private int _pdfPageIndex;
    private int _pdfPageCount;
    private int _pdfRenderGeneration;

    private async Task LoadPdfViewerAsync(FileDto file, string streamUrl, int generation)
    {
        var cancellationToken = _viewerLoadCts?.Token ?? CancellationToken.None;
        try
        {
            ShowViewerMessage("Downloading PDF preview...", loading: true);
            var bytes = await DownloadViewerBytesAsync(streamUrl, PdfViewerMaxBytes, cancellationToken);
            if (!ViewerLoadCurrent(generation, file.Id)) return;

            ShowViewerMessage("Opening PDF...", loading: true);
            var pdfStream = new InMemoryRandomAccessStream();
            PdfDocument? document = null;
            try
            {
                await pdfStream.WriteAsync(bytes.AsBuffer());
                pdfStream.Seek(0);
                document = await PdfDocument.LoadFromStreamAsync(pdfStream);
            }
            catch
            {
                pdfStream.Dispose();
                throw;
            }

            if (!ViewerLoadCurrent(generation, file.Id))
            {
                pdfStream.Dispose();
                return;
            }

            ResetPdfViewer();
            _pdfStream = pdfStream;
            _pdfDocument = document;
            _pdfPageIndex = 0;
            _pdfPageCount = document is null ? 0 : (int)Math.Min(int.MaxValue, document.PageCount);

            if (_pdfPageCount == 0)
            {
                ShowViewerMessage("This PDF does not contain any renderable pages.", loading: false);
                return;
            }

            PdfViewerPanel.Visibility = Visibility.Visible;
            PdfScrollViewer.ChangeView(0, 0, null, true);
            ViewerMessagePanel.Visibility = Visibility.Collapsed;
            ViewerLoadingRing.IsActive = false;
            await RenderPdfPageAsync(generation);
        }
        catch (OperationCanceledException) { }
        catch (ViewerFileTooLargeException)
        {
            if (ViewerLoadCurrent(generation, file.Id))
            {
                ShowViewerMessage(
                    $"This PDF is above the {UnadoptedDto.FormatBytes(PdfViewerMaxBytes)} in-memory preview limit. Use Download or Open externally instead.",
                    loading: false);
            }
        }
        catch
        {
            if (ViewerLoadCurrent(generation, file.Id))
            {
                ShowViewerMessage("Could not open this PDF. It may be password-protected, corrupt, or unsupported. Use Download or Open externally instead.", loading: false);
            }
        }
    }

    private double PdfBaseDisplayWidth()
    {
        var surfaceWidth = ViewerPanSurface.ActualWidth;
        if (double.IsNaN(surfaceWidth) || surfaceWidth < 240) surfaceWidth = 920;
        return Math.Clamp(surfaceWidth - 96, 480, 980);
    }

    private async Task RenderPdfPageAsync(int generation)
    {
        var document = _pdfDocument;
        if (document is null || _viewerFileId is null) return;
        var fileId = _viewerFileId;
        var renderGeneration = ++_pdfRenderGeneration;
        var cancellationToken = _viewerLoadCts?.Token ?? CancellationToken.None;

        PdfLoadingRing.Visibility = Visibility.Visible;
        PdfLoadingRing.IsActive = true;
        try
        {
            using var page = document.GetPage((uint)_pdfPageIndex);
            var displayWidth = PdfBaseDisplayWidth() * _viewerZoom;
            var renderWidth = (uint)Math.Clamp(PdfBaseDisplayWidth() * _viewerZoom * 1.5, 384, 2600);
            using var renderedStream = new InMemoryRandomAccessStream();
            var options = new PdfPageRenderOptions { DestinationWidth = renderWidth };
            await page.RenderToStreamAsync(renderedStream, options).AsTask(cancellationToken);
            if (renderGeneration != _pdfRenderGeneration || !ViewerLoadCurrent(generation, fileId) || _pdfDocument != document) return;

            renderedStream.Seek(0);
            var bitmap = new BitmapImage();
            await bitmap.SetSourceAsync(renderedStream);
            if (renderGeneration != _pdfRenderGeneration || !ViewerLoadCurrent(generation, fileId) || _pdfDocument != document) return;

            PdfPageImage.Source = bitmap;
            PdfPageImage.Width = displayWidth;
            PdfPageStatusText.Text = $"Page {_pdfPageIndex + 1} / {_pdfPageCount}";
            PdfPrevPageBtn.IsEnabled = _pdfPageIndex > 0;
            PdfNextPageBtn.IsEnabled = _pdfPageIndex + 1 < _pdfPageCount;
        }
        catch (OperationCanceledException) { }
        catch
        {
            if (renderGeneration == _pdfRenderGeneration && ViewerLoadCurrent(generation, fileId))
            {
                ShowViewerMessage("Could not render this PDF page. Try another page, Download, or Open externally.", loading: false);
            }
        }
        finally
        {
            if (renderGeneration == _pdfRenderGeneration)
            {
                PdfLoadingRing.IsActive = false;
                PdfLoadingRing.Visibility = Visibility.Collapsed;
            }
        }
    }

    private void ResetPdfViewer()
    {
        _pdfRenderGeneration++;
        _pdfDocument = null;
        _pdfStream?.Dispose();
        _pdfStream = null;
        _pdfPageIndex = 0;
        _pdfPageCount = 0;
        PdfPageImage.Source = null;
        PdfPageStatusText.Text = "Page – / –";
        PdfPrevPageBtn.IsEnabled = false;
        PdfNextPageBtn.IsEnabled = false;
        PdfLoadingRing.IsActive = false;
        PdfLoadingRing.Visibility = Visibility.Collapsed;
    }

    private void ShowPdfPage(int delta)
    {
        if (_pdfDocument is null || _pdfPageCount == 0 || _viewerFileId is null) return;
        var next = Math.Clamp(_pdfPageIndex + delta, 0, _pdfPageCount - 1);
        if (next == _pdfPageIndex) return;
        _pdfPageIndex = next;
        PdfScrollViewer.ChangeView(0, 0, null, true);
        _ = RenderPdfPageAsync(_viewerLoadGeneration);
    }

    private void PdfPrevPage_Click(object sender, RoutedEventArgs e) => ShowPdfPage(-1);
    private void PdfNextPage_Click(object sender, RoutedEventArgs e) => ShowPdfPage(1);
}
