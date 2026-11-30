using System.Diagnostics;
using System.Net.Http;
using System.Net.Http.Headers;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private const long PdfViewerMaxBytes = 64L * 1024 * 1024;
    private const long TextViewerMaxBytes = 8L * 1024 * 1024;

    private enum ViewerStreamPurpose
    {
        Inline,
        External
    }

    private sealed class ViewerStreamRequest
    {
        public string FileId { get; init; } = string.Empty;
        public ViewerStreamPurpose Purpose { get; init; }
        public bool Completed { get; set; }
    }

    private sealed class ViewerFileTooLargeException : Exception
    {
    }

    private static readonly HttpClient ViewerHttpClient = new(new HttpClientHandler { UseProxy = false });

    private static readonly HashSet<string> AudioExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        ".mp3", ".m4a", ".flac", ".wav", ".aac", ".ogg", ".opus", ".wma", ".aiff", ".alac", ".mid", ".midi"
    };

    private static readonly HashSet<string> TextExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        ".txt", ".log", ".csv", ".tsv", ".json", ".xml", ".yaml", ".yml", ".toml", ".ini", ".cfg", ".conf",
        ".cs", ".rs", ".go", ".py", ".java", ".kt", ".swift", ".c", ".h", ".cpp", ".hpp", ".cc", ".rb", ".php",
        ".sh", ".bash", ".zsh", ".ps1", ".lua", ".sql", ".js", ".mjs", ".cjs", ".ts", ".jsx", ".tsx", ".svelte", ".vue",
        ".html", ".htm", ".css", ".scss", ".sass", ".less", ".tex"
    };

    private readonly Queue<ViewerStreamRequest> _streamRequests = [];
    private readonly Dictionary<string, ViewerKind> _viewerKindsByFileId = [];
    private string? _viewerStreamUrl;
    private bool _viewerInlineStreamPending;
    private CancellationTokenSource? _viewerLoadCts;
    private int _viewerLoadGeneration;

    private static bool IsMarkdownExtension(string extension) =>
        extension.Equals(".md", StringComparison.OrdinalIgnoreCase) ||
        extension.Equals(".markdown", StringComparison.OrdinalIgnoreCase);

    private static ViewerKind ViewerKindForName(string name)
    {
        var extension = Path.GetExtension(name);
        if (extension.Equals(".pdf", StringComparison.OrdinalIgnoreCase)) return ViewerKind.Pdf;
        if (IsMarkdownExtension(extension)) return ViewerKind.Markdown;
        if (AudioExtensions.Contains(extension)) return ViewerKind.Audio;
        if (TextExtensions.Contains(extension)) return ViewerKind.Text;
        return ViewerKind.Other;
    }

    private static ViewerKind ViewerKindForMime(string? mimeType)
    {
        if (string.IsNullOrWhiteSpace(mimeType)) return ViewerKind.Other;
        var mime = mimeType.Split(';', 2)[0].Trim().ToLowerInvariant();
        if (mime == "application/pdf") return ViewerKind.Pdf;
        if (mime.StartsWith("audio/", StringComparison.Ordinal)) return ViewerKind.Audio;
        if (mime is "text/markdown" or "text/x-markdown") return ViewerKind.Markdown;
        if (mime.StartsWith("text/", StringComparison.Ordinal)) return ViewerKind.Text;
        return mime switch
        {
            "application/json" or "application/xml" or "application/javascript" or "application/x-javascript" or
            "application/x-yaml" or "application/yaml" or "application/toml" or "application/x-sh" => ViewerKind.Text,
            _ => ViewerKind.Other
        };
    }

    private ViewerKind ResolveViewerKind(FileDto file, string? mimeType = null)
    {
        if (file.IsImage) return ViewerKind.Image;
        if (file.IsVideo) return ViewerKind.Video;

        var extensionKind = ViewerKindForName(file.Name);
        var mimeKind = ViewerKindForMime(mimeType);

        var resolved = mimeKind is ViewerKind.Pdf or ViewerKind.Audio
            ? mimeKind
            : extensionKind != ViewerKind.Other
                ? extensionKind
                : mimeKind;

        if (resolved == ViewerKind.Other &&
            _viewerKindsByFileId.TryGetValue(file.Id, out var remembered))
        {
            resolved = remembered;
        }

        if (!string.IsNullOrWhiteSpace(mimeType) && resolved != ViewerKind.Other)
        {
            _viewerKindsByFileId[file.Id] = resolved;
        }
        return resolved;
    }

    private static bool IsStreamedDocumentKind(ViewerKind kind) =>
        kind is ViewerKind.Pdf or ViewerKind.Text or ViewerKind.Markdown or ViewerKind.Audio;

    private bool CanOpenInViewer(FileDto file) =>
        ResolveViewerKind(file) != ViewerKind.Other || file.HasPreview;

    private int BeginViewerLoad()
    {
        _viewerLoadCts?.Cancel();
        _viewerLoadCts?.Dispose();
        _viewerLoadCts = new CancellationTokenSource();
        return ++_viewerLoadGeneration;
    }

    private void CancelViewerLoad()
    {
        _viewerLoadCts?.Cancel();
        _viewerLoadCts?.Dispose();
        _viewerLoadCts = null;
        _viewerLoadGeneration++;
    }

    private bool ViewerLoadCurrent(int generation, string fileId) =>
        generation == _viewerLoadGeneration &&
        _viewerFileId == fileId &&
        ViewerOverlay.Visibility == Visibility.Visible;

    private void HideStreamedViewerPanels()
    {
        PdfViewerPanel.Visibility = Visibility.Collapsed;
        TextViewerPanel.Visibility = Visibility.Collapsed;
        MarkdownViewerPanel.Visibility = Visibility.Collapsed;
        AudioViewerPanel.Visibility = Visibility.Collapsed;
    }

    private void ResetViewerContentForOpen()
    {
        _viewerStreamUrl = null;
        _viewerInlineStreamPending = false;
        ResetPdfViewer();
        ResetTextViewer();
        ResetMarkdownViewer();
        ResetAudioViewer();
        HideStreamedViewerPanels();
        ViewerImage.Source = null;
        ViewerImage.Visibility = Visibility.Collapsed;
        ViewerMessagePanel.Visibility = Visibility.Visible;
    }

    private void ShowViewerMessage(string message, bool loading, string glyph = "\uE8A5")
    {
        HideStreamedViewerPanels();
        ViewerMessagePanel.Visibility = Visibility.Visible;
        ViewerLoadingRing.Visibility = loading ? Visibility.Visible : Visibility.Collapsed;
        ViewerLoadingRing.IsActive = loading;
        ViewerMessageIcon.Visibility = loading ? Visibility.Collapsed : Visibility.Visible;
        ViewerMessageIcon.Glyph = glyph;
        ViewerMessageText.Text = message;
    }

    private static long InlineViewerSizeCap(ViewerKind kind) => kind switch
    {
        ViewerKind.Pdf => PdfViewerMaxBytes,
        ViewerKind.Text or ViewerKind.Markdown => TextViewerMaxBytes,
        _ => long.MaxValue
    };

    private bool TryValidateInlineViewerSize(FileDto file, ViewerKind kind)
    {
        var cap = InlineViewerSizeCap(kind);
        if (cap == long.MaxValue || file.LogicalSize <= cap) return true;
        var kindLabel = kind switch
        {
            ViewerKind.Pdf => "PDF",
            ViewerKind.Markdown => "Markdown",
            _ => "text"
        };
        ShowViewerMessage(
            $"This {kindLabel} file is {UnadoptedDto.FormatBytes(file.LogicalSize)}, above the {UnadoptedDto.FormatBytes(cap)} in-memory preview limit. Use Download or Open externally instead.",
            loading: false);
        return false;
    }

    private void RequestInlineStream(string fileId)
    {
        var request = new ViewerStreamRequest { FileId = fileId, Purpose = ViewerStreamPurpose.Inline };
        _streamRequests.Enqueue(request);
        if (_viewerFileId == fileId)
        {
            _viewerInlineStreamPending = true;
            ViewerStreamBtn.IsEnabled = false;
            _ = FailInlineStreamIfQuietAsync(request, fileId, _viewerLoadGeneration, _viewerLoadCts?.Token ?? CancellationToken.None);
        }
        _core.Stream(fileId);
    }

    private async Task FailInlineStreamIfQuietAsync(ViewerStreamRequest request, string fileId, int generation, CancellationToken cancellationToken)
    {
        try
        {
            await Task.Delay(TimeSpan.FromSeconds(15), cancellationToken);
        }
        catch (OperationCanceledException)
        {
            return;
        }
        if (request.Completed || !ViewerLoadCurrent(generation, fileId)) return;
        _viewerInlineStreamPending = false;
        UpdateViewerChrome();
        ShowViewerMessage("Preparing this stream is taking longer than expected. You can wait, or use Download instead.", loading: false);
    }

    private void RequestExternalStream(string fileId)
    {
        _streamRequests.Enqueue(new ViewerStreamRequest { FileId = fileId, Purpose = ViewerStreamPurpose.External });
        _core.Stream(fileId);
    }

    private void HandleStreamUrlEvent(string streamUrl, string mimeType)
    {
        var request = _streamRequests.Count > 0 ? _streamRequests.Dequeue() : null;
        if (request is not null) request.Completed = true;
        if (request is null || request.Purpose == ViewerStreamPurpose.External)
        {
            OpenStreamExternally(streamUrl);
            return;
        }

        HandleInlineViewerStream(request.FileId, streamUrl, mimeType);
    }

    private void OpenStreamExternally(string streamUrl)
    {
        if (string.IsNullOrEmpty(streamUrl)) return;
        ShowInfo("Stream ready", streamUrl, InfoBarSeverity.Success, copyText: streamUrl);
        try
        {
            Process.Start(new ProcessStartInfo(streamUrl) { UseShellExecute = true });
        }
        catch { }
    }

    private void HandleInlineViewerStream(string fileId, string streamUrl, string mimeType)
    {
        if (_viewerFileId != fileId || !_filesById.TryGetValue(fileId, out var file)) return;

        _viewerInlineStreamPending = false;
        _viewerStreamUrl = streamUrl;
        var resolved = ResolveViewerKind(file, mimeType);
        if (resolved == ViewerKind.Other)
        {
            _viewerKind = ViewerKind.Other;
            ShowViewerMessage("No inline preview is available for this file type. Use Download or Open externally instead.", loading: false);
            UpdateViewerChrome();
            return;
        }

        if (resolved != _viewerKind)
        {
            _viewerKind = resolved;
            _viewerZoom = 1.0;
            ResetViewerTransform();
        }
        UpdateViewerChrome();

        if (!TryValidateInlineViewerSize(file, resolved)) return;

        switch (resolved)
        {
            case ViewerKind.Pdf:
                _ = LoadPdfViewerAsync(file, streamUrl, _viewerLoadGeneration);
                break;
            case ViewerKind.Text:
                _ = LoadTextViewerAsync(file, streamUrl, _viewerLoadGeneration);
                break;
            case ViewerKind.Markdown:
                _ = LoadMarkdownViewerAsync(file, streamUrl, _viewerLoadGeneration);
                break;
            case ViewerKind.Audio:
                ShowAudioViewer(file, streamUrl, mimeType);
                break;
            default:
                ShowViewerMessage("No inline preview is available for this file type. Use Download or Open externally instead.", loading: false);
                break;
        }
    }

    private static Task<byte[]> DownloadViewerBytesAsync(string url, long maxBytes, CancellationToken cancellationToken) =>
        DownloadViewerBytesAsync(url, maxBytes, cancellationToken, useRange: true);

    private static async Task<byte[]> DownloadViewerBytesAsync(string url, long maxBytes, CancellationToken cancellationToken, bool useRange)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, url);
        if (useRange)
        {
            request.Headers.Range = new RangeHeaderValue(0, maxBytes - 1);
        }
        using var response = await ViewerHttpClient.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken);
        if (useRange && (int)response.StatusCode == 416)
        {
            response.Dispose();
            return await DownloadViewerBytesAsync(url, maxBytes, cancellationToken, useRange: false);
        }
        response.EnsureSuccessStatusCode();
        var initialCapacity = 0;
        if (response.Content.Headers.ContentLength is long contentLength)
        {
            if (contentLength > maxBytes)
            {
                throw new ViewerFileTooLargeException();
            }
            initialCapacity = (int)contentLength;
        }
        if (response.Content.Headers.ContentRange?.Length is long rangeLength && rangeLength > maxBytes)
        {
            throw new ViewerFileTooLargeException();
        }

        await using var input = await response.Content.ReadAsStreamAsync(cancellationToken);
        using var output = new MemoryStream(initialCapacity);
        var buffer = new byte[64 * 1024];
        long total = 0;
        while (true)
        {
            var read = await input.ReadAsync(buffer, cancellationToken);
            if (read == 0) break;
            total += read;
            if (total > maxBytes)
            {
                throw new ViewerFileTooLargeException();
            }
            output.Write(buffer, 0, read);
        }
        return output.ToArray();
    }
}
