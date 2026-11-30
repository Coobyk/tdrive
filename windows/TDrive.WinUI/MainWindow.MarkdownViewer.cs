using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Media;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private const int MaxRenderedMarkdownBlocks = 2000;

    private async Task LoadMarkdownViewerAsync(FileDto file, string streamUrl, int generation)
    {
        var cancellationToken = _viewerLoadCts?.Token ?? CancellationToken.None;
        try
        {
            ShowViewerMessage("Downloading Markdown preview...", loading: true);
            var bytes = await DownloadViewerBytesAsync(streamUrl, TextViewerMaxBytes, cancellationToken);
            if (!ViewerLoadCurrent(generation, file.Id)) return;

            var text = DecodeViewerText(bytes);
            MarkdownRawText.Text = text;
            RenderMarkdown(text);
            SetMarkdownMode(rendered: true);
            MarkdownRenderedScroll.ChangeView(0, 0, null, true);
            MarkdownRawScroll.ChangeView(0, 0, null, true);
            HideStreamedViewerPanels();
            MarkdownViewerPanel.Visibility = Visibility.Visible;
            ViewerMessagePanel.Visibility = Visibility.Collapsed;
            ViewerLoadingRing.IsActive = false;
        }
        catch (OperationCanceledException) { }
        catch (ViewerFileTooLargeException)
        {
            if (ViewerLoadCurrent(generation, file.Id))
            {
                ShowViewerMessage(
                    $"This Markdown file is above the {UnadoptedDto.FormatBytes(TextViewerMaxBytes)} preview limit. Use Download or Open externally instead.",
                    loading: false);
            }
        }
        catch
        {
            if (ViewerLoadCurrent(generation, file.Id))
            {
                ShowViewerMessage("Could not open this Markdown file. Use Download or Open externally instead.", loading: false);
            }
        }
    }

    private void RenderMarkdown(string source)
    {
        MarkdownRenderedView.Blocks.Clear();
        var lines = source.Replace("\r\n", "\n").Replace('\r', '\n').Split('\n');
        var paragraphLines = new List<string>();
        var codeLines = new List<string>();
        var inCodeBlock = false;
        var limitReached = false;

        void AddBlock(Block block)
        {
            if (limitReached) return;
            if (MarkdownRenderedView.Blocks.Count >= MaxRenderedMarkdownBlocks)
            {
                MarkdownRenderedView.Blocks.Add(new Paragraph
                {
                    Margin = new Thickness(0, 10, 0, 0),
                    FontSize = 12,
                    Inlines = { new Run { Text = "Rendered preview truncated for performance. Switch to Raw for the full text." } }
                });
                limitReached = true;
                return;
            }
            MarkdownRenderedView.Blocks.Add(block);
        }

        void FlushParagraph()
        {
            if (paragraphLines.Count == 0) return;
            var text = string.Join(' ', paragraphLines.Select(line => line.Trim()));
            var paragraph = new Paragraph { Margin = new Thickness(0, 0, 0, 10), FontSize = 14 };
            AddMarkdownInlines(paragraph, text);
            AddBlock(paragraph);
            paragraphLines.Clear();
        }

        void FlushCodeBlock()
        {
            if (codeLines.Count == 0) return;
            AddBlock(new Paragraph
            {
                Margin = new Thickness(0, 2, 0, 10),
                FontSize = 12.5,
                FontFamily = new FontFamily("Cascadia Mono"),
                Inlines = { new Run { Text = string.Join('\n', codeLines) } }
            });
            codeLines.Clear();
        }

        foreach (var line in lines)
        {
            if (limitReached) break;
            var trimmedStart = line.TrimStart();
            if (trimmedStart.StartsWith("```", StringComparison.Ordinal))
            {
                if (inCodeBlock)
                {
                    FlushCodeBlock();
                    inCodeBlock = false;
                }
                else
                {
                    FlushParagraph();
                    inCodeBlock = true;
                }
                continue;
            }
            if (inCodeBlock)
            {
                codeLines.Add(line);
                continue;
            }
            if (string.IsNullOrWhiteSpace(line))
            {
                FlushParagraph();
                continue;
            }

            var headingLevel = MarkdownHeadingLevel(line);
            if (headingLevel > 0)
            {
                FlushParagraph();
                var size = headingLevel switch
                {
                    1 => 25.0,
                    2 => 21.0,
                    3 => 18.0,
                    4 => 16.0,
                    _ => 14.5
                };
                var heading = new Paragraph
                {
                    Margin = new Thickness(0, headingLevel <= 2 ? 10 : 6, 0, headingLevel <= 2 ? 10 : 6),
                    FontSize = size,
                    FontWeight = FontWeights.SemiBold
                };
                AddMarkdownInlines(heading, line[(headingLevel + 1)..].Trim());
                AddBlock(heading);
                continue;
            }

            if (IsMarkdownHorizontalRule(trimmedStart))
            {
                FlushParagraph();
                AddBlock(new Paragraph
                {
                    Margin = new Thickness(0, 4, 0, 12),
                    FontSize = 12,
                    Inlines = { new Run { Text = "────────────────────────" } }
                });
                continue;
            }

            if (TryMarkdownListItem(line, out var marker, out var itemText))
            {
                FlushParagraph();
                var item = new Paragraph { Margin = new Thickness(18, 0, 0, 5), FontSize = 14 };
                AddMarkdownInlines(item, $"{marker}  {itemText}");
                AddBlock(item);
                continue;
            }

            if (trimmedStart.StartsWith('>'))
            {
                FlushParagraph();
                var quoteText = trimmedStart[1..].TrimStart();
                var quote = new Paragraph { Margin = new Thickness(14, 2, 0, 8), FontSize = 14 };
                AddMarkdownInlines(quote, $"▍ {quoteText}");
                AddBlock(quote);
                continue;
            }

            paragraphLines.Add(line.TrimEnd());
        }

        if (!limitReached)
        {
            FlushCodeBlock();
            FlushParagraph();
        }
        if (MarkdownRenderedView.Blocks.Count == 0)
        {
            MarkdownRenderedView.Blocks.Add(new Paragraph
            {
                FontSize = 14,
                Inlines = { new Run { Text = "Empty Markdown document." } }
            });
        }
    }

    private static int MarkdownHeadingLevel(string line)
    {
        var level = 0;
        while (level < line.Length && level < 6 && line[level] == '#') level++;
        return level > 0 && level < line.Length && line[level] == ' ' ? level : 0;
    }

    private static bool IsMarkdownHorizontalRule(string trimmed)
    {
        if (trimmed.Length < 3) return false;
        var marker = trimmed[0];
        if (marker is not ('-' or '*' or '_')) return false;
        return trimmed.All(c => c == marker || c == ' ');
    }

    private static bool TryMarkdownListItem(string line, out string marker, out string text)
    {
        marker = string.Empty;
        text = string.Empty;
        var trimmed = line.TrimStart();
        if (trimmed.Length > 2 && (trimmed[0] is '-' or '*' or '+') && trimmed[1] == ' ')
        {
            marker = "•";
            text = trimmed[2..].TrimStart();
            return true;
        }

        var digits = 0;
        while (digits < trimmed.Length && char.IsDigit(trimmed[digits])) digits++;
        if (digits == 0 || digits + 1 >= trimmed.Length || trimmed[digits] != '.' || trimmed[digits + 1] != ' ')
        {
            return false;
        }
        marker = trimmed[..(digits + 1)];
        text = trimmed[(digits + 2)..].TrimStart();
        return true;
    }

    private static void AddMarkdownInlines(Paragraph paragraph, string text)
    {
        var position = 0;
        while (position < text.Length)
        {
            var token = FindMarkdownInlineToken(text, position);
            if (token < 0)
            {
                AddMarkdownRun(paragraph, text[position..]);
                break;
            }
            if (token > position)
            {
                AddMarkdownRun(paragraph, text[position..token]);
            }

            var doubleMarker = token + 1 < text.Length &&
                ((text[token] == '*' && text[token + 1] == '*') || (text[token] == '_' && text[token + 1] == '_'));
            if (doubleMarker && token + 2 < text.Length)
            {
                var delimiter = text.Substring(token, 2);
                var close = text.IndexOf(delimiter, token + 2, StringComparison.Ordinal);
                if (close > token + 2)
                {
                    AddMarkdownRun(paragraph, text[(token + 2)..close], bold: true);
                    position = close + 2;
                    continue;
                }
            }

            if (text[token] == '`')
            {
                var close = text.IndexOf('`', token + 1);
                if (close > token + 1)
                {
                    AddMarkdownRun(paragraph, text[(token + 1)..close], monospace: true);
                    position = close + 1;
                    continue;
                }
            }

            if (text[token] is '*' or '_')
            {
                var marker = text[token];
                var close = text.IndexOf(marker, token + 1);
                if (close > token + 1)
                {
                    AddMarkdownRun(paragraph, text[(token + 1)..close], italic: true);
                    position = close + 1;
                    continue;
                }
            }

            if (text[token] == '[' && TryParseMarkdownLink(text, token, out var label, out var url, out var consumed))
            {
                if (Uri.TryCreate(url, UriKind.Absolute, out var uri) && uri.Scheme is "http" or "https")
                {
                    var hyperlink = new Hyperlink { NavigateUri = uri };
                    hyperlink.Inlines.Add(new Run { Text = label });
                    paragraph.Inlines.Add(hyperlink);
                }
                else
                {
                    AddMarkdownRun(paragraph, label);
                }
                position = token + consumed;
                continue;
            }

            AddMarkdownRun(paragraph, text[token].ToString());
            position = token + 1;
        }
    }

    private static int FindMarkdownInlineToken(string text, int start)
    {
        for (var i = start; i < text.Length; i++)
        {
            if (text[i] is '*' or '_' or '`' or '[') return i;
        }
        return -1;
    }

    private static bool TryParseMarkdownLink(string text, int start, out string label, out string url, out int consumed)
    {
        label = string.Empty;
        url = string.Empty;
        consumed = 0;
        var labelEnd = text.IndexOf(']', start + 1);
        if (labelEnd <= start + 1 || labelEnd + 1 >= text.Length || text[labelEnd + 1] != '(') return false;
        var urlEnd = text.IndexOf(')', labelEnd + 2);
        if (urlEnd <= labelEnd + 2) return false;
        label = text[(start + 1)..labelEnd];
        url = text[(labelEnd + 2)..urlEnd];
        consumed = urlEnd - start + 1;
        return true;
    }

    private static void AddMarkdownRun(Paragraph paragraph, string text, bool bold = false, bool italic = false, bool monospace = false)
    {
        if (text.Length == 0) return;
        var run = new Run { Text = text };
        if (bold) run.FontWeight = FontWeights.Bold;
        if (italic) run.FontStyle = Windows.UI.Text.FontStyle.Italic;
        if (monospace)
        {
            run.FontFamily = new FontFamily("Cascadia Mono");
            run.FontSize = 12.5;
        }
        paragraph.Inlines.Add(run);
    }

    private void SetMarkdownMode(bool rendered)
    {
        MarkdownRenderedScroll.Visibility = rendered ? Visibility.Visible : Visibility.Collapsed;
        MarkdownRawScroll.Visibility = rendered ? Visibility.Collapsed : Visibility.Visible;
        MarkdownRenderedBtn.Opacity = rendered ? 1.0 : 0.62;
        MarkdownRawBtn.Opacity = rendered ? 0.62 : 1.0;
    }

    private void MarkdownRendered_Click(object sender, RoutedEventArgs e) => SetMarkdownMode(rendered: true);
    private void MarkdownRaw_Click(object sender, RoutedEventArgs e) => SetMarkdownMode(rendered: false);

    private void ResetMarkdownViewer()
    {
        MarkdownRenderedView.Blocks.Clear();
        MarkdownRawText.Text = string.Empty;
        SetMarkdownMode(rendered: true);
    }
}
