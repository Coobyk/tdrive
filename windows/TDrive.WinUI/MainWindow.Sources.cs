using System.Collections.ObjectModel;
using System.Diagnostics;
using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.System;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private enum SourceStreamPurpose
    {
        Playback,
        Thumbnail
    }

    private sealed class SourceGroupChoice
    {
        public string? Id { get; init; }
        public string Name { get; init; } = string.Empty;
        public override string ToString() => Name;
    }

    private sealed class SourceDestinationChoice
    {
        public string Id { get; init; } = string.Empty;
        public string Path { get; init; } = string.Empty;
        public override string ToString() => Path;
    }

    private readonly ObservableCollection<SourceListRowViewModel> _sourceRows = [];
    private readonly ObservableCollection<SourceTopicRowViewModel> _sourceTopicRows = [];
    private readonly ObservableCollection<SourceMediaItemViewModel> _sourceMediaItems = [];
    private readonly Dictionary<string, SourceConnectionDto> _sourcesByKey = [];
    private readonly Dictionary<long, Queue<SourceStreamPurpose>> _sourceStreamRequests = [];
    private readonly HashSet<long> _sourceThumbnailRequested = [];

    private SourceOrganizationDto _sourceOrganization = new();
    private SourceConnectionDto? _selectedSource;
    private bool _sourcePickerPending;
    private bool _suppressSourceSelection;
    private bool _suppressTopicSelection;
    private bool _sourceMediaLoading;
    private bool _sourceMediaExpectingFirstPage;
    private bool _sourceHasMore;
    private bool _sourceTopicsLoading;
    private bool _sourceTopicsHaveMore;
    private long _sourceNextOffsetId;
    private long _sourceTopicNextDate;
    private long _sourceTopicNextId;
    private long _sourceTopicNextTopic;
    private long _sourceTopicId;
    private string _sourceMediaKind = "all";
    private string _sourceMediaQuery = string.Empty;

    private static string SourceKey(string kind, long id) => SourceDtoFormatting.ConnectionKey(kind, id);

    private void HandleSourceCandidates(JsonElement root)
    {
        if (!root.TryGetProperty("candidates", out var arr)) return;
        var candidates = JsonSerializer.Deserialize<List<SourceCandidateDto>>(arr.GetRawText()) ?? [];
        if (!_sourcePickerPending) return;
        _sourcePickerPending = false;
        _ = ShowAddSourceDialogAsync(candidates);
    }

    private void HandleSourcesList(JsonElement root)
    {
        var sources = root.TryGetProperty("sources", out var arr)
            ? JsonSerializer.Deserialize<List<SourceConnectionDto>>(arr.GetRawText()) ?? []
            : [];
        if (root.TryGetProperty("organization", out var orgEl))
        {
            _sourceOrganization = JsonSerializer.Deserialize<SourceOrganizationDto>(orgEl.GetRawText()) ?? new();
        }
        ReplaceSources(sources);
    }

    private void HandleSourceConnected(JsonElement root)
    {
        if (!root.TryGetProperty("connection", out var el)) return;
        var conn = JsonSerializer.Deserialize<SourceConnectionDto>(el.GetRawText());
        if (conn is null) return;
        _sourcesByKey[conn.Key] = conn;
        RebuildSourceRows();
        ShowInfo("Source connected", conn.Title, InfoBarSeverity.Success);
    }

    private void HandleSourceDisconnected(JsonElement root)
    {
        var kind = root.TryGetProperty("peer_kind", out var k) ? k.GetString() ?? "" : "";
        var id = root.TryGetProperty("peer_id", out var i) ? i.GetInt64() : 0;
        var generation = root.TryGetProperty("generation", out var g) ? g.GetString() ?? "" : "";
        var key = SourceKey(kind, id);
        if (_sourcesByKey.TryGetValue(key, out var existing) && existing.Generation == generation)
        {
            _sourcesByKey.Remove(key);
        }
        if (_selectedSource is not null && _selectedSource.Key == key && _selectedSource.Generation == generation)
        {
            ClearSelectedSource();
        }
        RebuildSourceRows();
    }

    private void HandleSourceOrganization(JsonElement root)
    {
        if (!root.TryGetProperty("organization", out var orgEl)) return;
        _sourceOrganization = JsonSerializer.Deserialize<SourceOrganizationDto>(orgEl.GetRawText()) ?? new();
        RebuildSourceRows();
    }

    private void ReplaceSources(List<SourceConnectionDto> sources)
    {
        _sourcesByKey.Clear();
        foreach (var source in sources) _sourcesByKey[source.Key] = source;
        if (_selectedSource is not null)
        {
            if (!_sourcesByKey.TryGetValue(_selectedSource.Key, out var current) || current.Generation != _selectedSource.Generation)
            {
                ClearSelectedSource();
            }
            else
            {
                _selectedSource = current;
            }
        }
        RebuildSourceRows();
    }

    private void RebuildSourceRows()
    {
        var selectedKey = _selectedSource?.Key;
        _suppressSourceSelection = true;
        _sourceRows.Clear();

        var assignments = _sourceOrganization.Assignments
            .GroupBy(a => a.GroupId)
            .ToDictionary(g => g.Key, g => g.ToList());
        var groupedKeys = new HashSet<string>();
        foreach (var group in _sourceOrganization.Groups.OrderBy(g => g.Name, StringComparer.OrdinalIgnoreCase))
        {
            _sourceRows.Add(new SourceListRowViewModel
            {
                Key = "group:" + group.Id,
                IsGroup = true,
                Group = group,
                Title = group.Name,
                Subtitle = "Source group",
                IndentLevel = 0
            });
            if (!assignments.TryGetValue(group.Id, out var rows)) continue;
            foreach (var assignment in rows)
            {
                var key = SourceKey(assignment.PeerKind, assignment.PeerId);
                if (!_sourcesByKey.TryGetValue(key, out var source) || source.Generation != assignment.Generation) continue;
                groupedKeys.Add(key);
                _sourceRows.Add(ConnectionRow(source, 1));
            }
        }

        var ungrouped = _sourcesByKey.Values
            .Where(s => !groupedKeys.Contains(s.Key))
            .OrderBy(s => s.Title, StringComparer.OrdinalIgnoreCase)
            .ToList();
        if (ungrouped.Count > 0)
        {
            _sourceRows.Add(new SourceListRowViewModel
            {
                Key = "group:ungrouped",
                IsGroup = true,
                Group = null,
                Title = "Ungrouped",
                Subtitle = "Sources",
                IndentLevel = 0
            });
            foreach (var source in ungrouped) _sourceRows.Add(ConnectionRow(source, 1));
        }

        if (selectedKey is not null)
        {
            var selectedRow = _sourceRows.FirstOrDefault(r => r.Connection?.Key == selectedKey);
            if (selectedRow is not null) SourceConnectionsListView.SelectedItem = selectedRow;
        }
        _suppressSourceSelection = false;
    }

    private static SourceListRowViewModel ConnectionRow(SourceConnectionDto source, int indent) => new()
    {
        Key = "source:" + source.Key,
        IsGroup = false,
        Connection = source,
        Title = source.Title,
        Subtitle = source.Subtitle,
        IndentLevel = indent
    };

    private void SourceConnections_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_suppressSourceSelection) return;
        if (SourceConnectionsListView.SelectedItem is SourceListRowViewModel { Connection: not null } row)
        {
            SelectSource(row.Connection);
        }
    }

    private void SelectSource(SourceConnectionDto source)
    {
        if (_selectedSource is not null && _selectedSource.Key == source.Key && _selectedSource.Generation == source.Generation) return;
        _selectedSource = source;
        SourceEmptyPanel.Visibility = Visibility.Collapsed;
        SourceBrowserPanel.Visibility = Visibility.Visible;
        SourceTitleText.Text = source.Title;
        SourceSubtitleText.Text = source.Subtitle + (source.Protected ? " · protected content cannot be copied" : "");
        _sourceTopicId = 0;
        ResetTopics();
        ResetMediaBrowse();
        if (source.Forum) LoadTopics(reset: true);
    }

    private void ClearSelectedSource()
    {
        _selectedSource = null;
        SourceEmptyPanel.Visibility = Visibility.Visible;
        SourceBrowserPanel.Visibility = Visibility.Collapsed;
        _sourceMediaItems.Clear();
        _sourceStreamRequests.Clear();
        _sourceThumbnailRequested.Clear();
        ResetTopics();
    }

    private void ResetTopics()
    {
        _suppressTopicSelection = true;
        _sourceTopicRows.Clear();
        _sourceTopicRows.Add(new SourceTopicRowViewModel { Id = 0, Title = "All topics", Subtitle = "Whole forum", IsAllTopics = true });
        SourceTopicsListView.SelectedIndex = 0;
        _suppressTopicSelection = false;
        _sourceTopicNextDate = 0;
        _sourceTopicNextId = 0;
        _sourceTopicNextTopic = 0;
        _sourceTopicsHaveMore = false;
        _sourceTopicsLoading = false;
        SourceTopicsPanel.Visibility = _selectedSource?.Forum == true ? Visibility.Visible : Visibility.Collapsed;
        MoreTopicsBtn.Visibility = Visibility.Collapsed;
    }

    private void ResetMediaBrowse()
    {
        _sourceMediaItems.Clear();
        _sourceThumbnailRequested.Clear();
        _sourceNextOffsetId = 0;
        _sourceHasMore = true;
        _sourceMediaExpectingFirstPage = true;
        _sourceMediaQuery = SourceSearchBox.Text.Trim();
        UpdateSourceLoading(false);
        SourceMediaEmptyPanel.Visibility = Visibility.Collapsed;
        LoadSourceMedia(reset: true);
    }

    private void UpdateSourceLoading(bool loading)
    {
        _sourceMediaLoading = loading;
        SourceLoadingRing.IsActive = loading;
        SourceLoadingRing.Visibility = loading ? Visibility.Visible : Visibility.Collapsed;
        SourceLoadMoreBtn.Visibility = !loading && _sourceHasMore && _sourceMediaItems.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void LoadSourceMedia(bool reset)
    {
        if (_selectedSource is null || _sourceMediaLoading) return;
        if (!reset && !_sourceHasMore) return;
        if (reset)
        {
            _sourceNextOffsetId = 0;
            _sourceHasMore = true;
            _sourceMediaExpectingFirstPage = true;
            _sourceMediaQuery = SourceSearchBox.Text.Trim();
        }
        UpdateSourceLoading(true);
        _core.SourceBrowse(_selectedSource, reset ? 0 : _sourceNextOffsetId, 50, _sourceMediaKind, _sourceMediaQuery, _sourceTopicId);
    }

    private void HandleSourceMediaPage(JsonElement root)
    {
        if (!root.TryGetProperty("page", out var pageEl)) return;
        var page = JsonSerializer.Deserialize<SourceMediaPageDto>(pageEl.GetRawText());
        if (page is null || _selectedSource is null) return;
        if (page.PeerKind != _selectedSource.Kind || page.PeerId != _selectedSource.Id || page.Generation != _selectedSource.Generation) return;
        if (page.TopicId != _sourceTopicId || !_sourceMediaLoading) return;

        if (_sourceMediaExpectingFirstPage)
        {
            _sourceMediaItems.Clear();
            _sourceThumbnailRequested.Clear();
        }
        var existing = _sourceMediaItems.Select(m => m.MsgId).ToHashSet();
        foreach (var item in page.Items)
        {
            if (!existing.Add(item.MsgId)) continue;
            var vm = new SourceMediaItemViewModel(item);
            _sourceMediaItems.Add(vm);
            if (vm.IsImage && vm.Streamable) EnqueueSourceStream(vm, SourceStreamPurpose.Thumbnail);
        }
        _sourceMediaExpectingFirstPage = false;
        _sourceNextOffsetId = page.NextOffsetId;
        _sourceHasMore = page.HasMore && page.NextOffsetId > 0;
        RecomputeAlbumHeaders();
        SourceMediaEmptyPanel.Visibility = _sourceMediaItems.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        UpdateSourceLoading(false);
    }

    private void RecomputeAlbumHeaders()
    {
        var items = _sourceMediaItems.ToList();
        for (var i = 0; i < items.Count; i++)
        {
            var group = items[i].GroupedId;
            if (group is null)
            {
                items[i].SetAlbumHeader(string.Empty);
                continue;
            }
            var count = 1;
            while (i + count < items.Count && items[i + count].GroupedId == group) count++;
            items[i].SetAlbumHeader(count > 1 ? $"Album · {count} items" : string.Empty);
            for (var j = 1; j < count; j++) items[i + j].SetAlbumHeader(string.Empty);
            i += count - 1;
        }
    }

    private void LoadTopics(bool reset)
    {
        if (_selectedSource is null || !_selectedSource.Forum || _sourceTopicsLoading) return;
        if (!reset && !_sourceTopicsHaveMore) return;
        if (reset)
        {
            _sourceTopicNextDate = 0;
            _sourceTopicNextId = 0;
            _sourceTopicNextTopic = 0;
        }
        _sourceTopicsLoading = true;
        _core.SourceTopics(_selectedSource, string.Empty, _sourceTopicNextDate, _sourceTopicNextId, _sourceTopicNextTopic, 30);
    }

    private void HandleSourceTopicPage(JsonElement root)
    {
        if (!root.TryGetProperty("page", out var pageEl)) return;
        var page = JsonSerializer.Deserialize<SourceTopicPageDto>(pageEl.GetRawText());
        if (page is null || _selectedSource is null) return;
        if (page.PeerKind != _selectedSource.Kind || page.PeerId != _selectedSource.Id || page.Generation != _selectedSource.Generation) return;
        _sourceTopicsLoading = false;
        var existing = _sourceTopicRows.Select(t => t.Id).ToHashSet();
        foreach (var topic in page.Topics)
        {
            if (!existing.Add(topic.Id)) continue;
            var flags = new List<string>();
            if (topic.Closed) flags.Add("closed");
            if (topic.Hidden) flags.Add("hidden");
            _sourceTopicRows.Add(new SourceTopicRowViewModel
            {
                Id = topic.Id,
                Title = topic.Title,
                Subtitle = flags.Count == 0 ? "Forum topic" : string.Join(" · ", flags)
            });
        }
        _sourceTopicNextDate = page.NextOffsetDate;
        _sourceTopicNextId = page.NextOffsetId;
        _sourceTopicNextTopic = page.NextOffsetTopic;
        _sourceTopicsHaveMore = page.HasMore;
        MoreTopicsBtn.Visibility = page.HasMore ? Visibility.Visible : Visibility.Collapsed;
    }

    private void SourceTopics_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_suppressTopicSelection) return;
        if (SourceTopicsListView.SelectedItem is not SourceTopicRowViewModel row) return;
        if (row.Id == _sourceTopicId) return;
        _sourceTopicId = row.Id;
        ResetMediaBrowse();
    }

    private void MoreTopics_Click(object sender, RoutedEventArgs e) => LoadTopics(reset: false);

    private void SourceFilter_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not RadioButton button) return;
        var kind = button.Tag as string ?? "all";
        if (kind == _sourceMediaKind) return;
        _sourceMediaKind = kind;
        ResetMediaBrowse();
    }

    private void SourceSearch_Click(object sender, RoutedEventArgs e) => ResetMediaBrowse();

    private void SourceSearchBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Enter) ResetMediaBrowse();
    }

    private void RefreshSource_Click(object sender, RoutedEventArgs e)
    {
        _core.SourcesList();
        if (_selectedSource?.Forum == true) LoadTopics(reset: true);
        ResetMediaBrowse();
    }

    private void SourceLoadMore_Click(object sender, RoutedEventArgs e) => LoadSourceMedia(reset: false);

    private void SourceMediaScroll_ViewChanged(object sender, ScrollViewerViewChangedEventArgs e)
    {
        if (SourceMediaScroll.ScrollableHeight <= 0) return;
        if (SourceMediaScroll.VerticalOffset >= SourceMediaScroll.ScrollableHeight - 260)
        {
            LoadSourceMedia(reset: false);
        }
    }

    private SourceMediaItemViewModel? SourceMediaFromTag(object? tag)
    {
        if (tag is not long msgId) return null;
        return _sourceMediaItems.FirstOrDefault(m => m.MsgId == msgId);
    }

    private void SourceMediaPlay_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement el) return;
        if (SourceMediaFromTag(el.Tag) is { } item) EnqueueSourceStream(item, SourceStreamPurpose.Playback);
    }

    private void EnqueueSourceStream(SourceMediaItemViewModel item, SourceStreamPurpose purpose)
    {
        if (_selectedSource is null || !item.Streamable) return;
        if (purpose == SourceStreamPurpose.Thumbnail && !_sourceThumbnailRequested.Add(item.MsgId)) return;
        if (!_sourceStreamRequests.TryGetValue(item.MsgId, out var queue))
        {
            queue = new Queue<SourceStreamPurpose>();
            _sourceStreamRequests[item.MsgId] = queue;
        }
        queue.Enqueue(purpose);
        if (queue.Count == 1) _core.SourceStream(_selectedSource, item.MsgId);
    }

    private void HandleSourceStreamUrl(JsonElement root)
    {
        var url = root.TryGetProperty("url", out var u) ? u.GetString() ?? "" : "";
        var msgId = root.TryGetProperty("msg_id", out var m) ? m.GetInt64() : 0;
        if (string.IsNullOrEmpty(url) || _selectedSource is null) return;
        if (!_sourceStreamRequests.TryGetValue(msgId, out var queue) || queue.Count == 0) return;
        var purpose = queue.Dequeue();
        if (queue.Count == 0) _sourceStreamRequests.Remove(msgId);
        else _core.SourceStream(_selectedSource, msgId);

        if (purpose == SourceStreamPurpose.Thumbnail)
        {
            _sourceMediaItems.FirstOrDefault(m => m.MsgId == msgId)?.SetThumbnailUrl(url);
            return;
        }
        try
        {
            Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });
        }
        catch
        {
            ShowInfo("Stream ready", url, InfoBarSeverity.Informational, copyText: url);
        }
    }

    private async Task ShowAddSourceDialogAsync(List<SourceCandidateDto> candidates)
    {
        var list = new ListView
        {
            ItemsSource = candidates,
            SelectionMode = ListViewSelectionMode.Single,
            Height = 280,
            Width = 520
        };
        var linkBox = new TextBox { PlaceholderText = "@channel or https://t.me/channel", Margin = new Thickness(0, 10, 0, 0) };
        var content = new StackPanel
        {
            Children =
            {
                new TextBlock { Text = "Choose one of your dialogs, or enter a public channel link.", TextWrapping = TextWrapping.Wrap },
                list,
                linkBox
            }
        };
        var dialog = new ContentDialog
        {
            Title = "Add source",
            Content = content,
            PrimaryButtonText = "Connect",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;
        var input = linkBox.Text.Trim();
        if (!string.IsNullOrWhiteSpace(input))
        {
            _core.SourceConnectPublic(input);
        }
        else if (list.SelectedItem is SourceCandidateDto candidate)
        {
            _core.SourceConnect(candidate);
        }
    }

    private void AddSource_Click(object sender, RoutedEventArgs e)
    {
        _sourcePickerPending = true;
        _core.SourceCandidates();
    }

    private async void NewSourceGroup_Click(object sender, RoutedEventArgs e) => await ShowSourceGroupDialogAsync(null);

    private async void RenameSourceGroup_Click(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement el && el.Tag is string key && key.StartsWith("group:", StringComparison.Ordinal))
        {
            var id = key[6..];
            var group = _sourceOrganization.Groups.FirstOrDefault(g => g.Id == id);
            if (group is not null) await ShowSourceGroupDialogAsync(group);
        }
    }

    private async Task ShowSourceGroupDialogAsync(SourceGroupDto? group)
    {
        var box = new TextBox { Header = "Group name", Text = group?.Name ?? string.Empty, MaxLength = 80 };
        var dialog = new ContentDialog
        {
            Title = group is null ? "Create source group" : "Rename source group",
            Content = box,
            PrimaryButtonText = "Save",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrWhiteSpace(box.Text))
        {
            _core.SourceGroupSave(group?.Id, box.Text.Trim());
        }
    }

    private async void DeleteSourceGroup_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement el || el.Tag is not string key || !key.StartsWith("group:", StringComparison.Ordinal)) return;
        var id = key[6..];
        var group = _sourceOrganization.Groups.FirstOrDefault(g => g.Id == id);
        if (group is null) return;
        var dialog = new ContentDialog
        {
            Title = "Delete source group?",
            Content = $"Delete “{group.Name}”? Sources in it become ungrouped; they are not disconnected.",
            PrimaryButtonText = "Delete",
            CloseButtonText = "Cancel",
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary) _core.SourceGroupDelete(id);
    }

    private SourceConnectionDto? SourceFromRowTag(object? tag)
    {
        if (tag is not string key || !key.StartsWith("source:", StringComparison.Ordinal)) return null;
        var sourceKey = key[7..];
        return _sourcesByKey.TryGetValue(sourceKey, out var source) ? source : null;
    }

    private async void MoveSource_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement el || SourceFromRowTag(el.Tag) is not { } source) return;
        var choices = new List<SourceGroupChoice> { new() { Id = null, Name = "Ungrouped" } };
        choices.AddRange(_sourceOrganization.Groups.Select(g => new SourceGroupChoice { Id = g.Id, Name = g.Name }));
        var currentGroup = _sourceOrganization.Assignments.FirstOrDefault(a =>
            a.PeerKind == source.Kind && a.PeerId == source.Id && a.Generation == source.Generation)?.GroupId;
        var combo = new ComboBox
        {
            ItemsSource = choices,
            DisplayMemberPath = nameof(SourceGroupChoice.Name),
            SelectedIndex = Math.Max(0, choices.FindIndex(c => c.Id == currentGroup)),
            HorizontalAlignment = HorizontalAlignment.Stretch
        };
        var dialog = new ContentDialog
        {
            Title = "Move source to group",
            Content = combo,
            PrimaryButtonText = "Move",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && combo.SelectedItem is SourceGroupChoice choice)
        {
            _core.SourceMoveGroup(source, choice.Id);
        }
    }

    private async void DisconnectSource_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement el || SourceFromRowTag(el.Tag) is not { } source) return;
        var dialog = new ContentDialog
        {
            Title = "Disconnect source?",
            Content = $"Disconnect “{source.Title}”? Outstanding pages and copies for its current generation become invalid.",
            PrimaryButtonText = "Disconnect",
            CloseButtonText = "Cancel",
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary) _core.SourceDisconnect(source);
    }

    private async void SourceMediaSave_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement el || SourceMediaFromTag(el.Tag) is not { } item || _selectedSource is null) return;
        await ShowSourceSaveDialogAsync(item, _selectedSource);
    }

    private List<SourceDestinationChoice> SourceDestinations()
    {
        var result = new List<SourceDestinationChoice> { new() { Id = string.Empty, Path = "/ (root)" } };
        foreach (var folder in _foldersById.Values.Where(f => !f.Tombstoned).OrderBy(f => GetFolderPath(f.Id), StringComparer.OrdinalIgnoreCase))
        {
            result.Add(new SourceDestinationChoice { Id = folder.Id, Path = GetFolderPath(folder.Id) });
        }
        return result;
    }

    private async Task ShowSourceSaveDialogAsync(SourceMediaItemViewModel item, SourceConnectionDto source)
    {
        var destinations = SourceDestinations();
        var combo = new ComboBox
        {
            Header = "Destination folder in current drive",
            ItemsSource = destinations,
            DisplayMemberPath = nameof(SourceDestinationChoice.Path),
            SelectedIndex = 0,
            HorizontalAlignment = HorizontalAlignment.Stretch
        };
        var fast = new RadioButton
        {
            Content = new TextBlock
            {
                Text = "Fast copy — Telegram re-send; stored UNENCRYPTED even in an encrypted drive",
                TextWrapping = TextWrapping.Wrap
            },
            GroupName = "SourceCopyMode",
            IsChecked = item.CanFastCopy,
            IsEnabled = item.CanFastCopy
        };
        var encrypted = new RadioButton
        {
            Content = new TextBlock
            {
                Text = "Encrypted copy — download through the source stream and re-upload through TDrive encryption",
                TextWrapping = TextWrapping.Wrap
            },
            GroupName = "SourceCopyMode",
            IsChecked = !item.CanFastCopy,
            IsEnabled = item.CanEncryptedCopy && _vaultUnlocked
        };
        var warning = new TextBlock
        {
            Text = _vaultUnlocked
                ? "Encrypted copies appear in the transfer panel and are resumable after the upload stage begins."
                : "Encrypted copy requires the vault to be configured and unlocked in this personal drive.",
            TextWrapping = TextWrapping.Wrap,
            Foreground = (Microsoft.UI.Xaml.Media.Brush)Microsoft.UI.Xaml.Application.Current.Resources["TextFillColorSecondaryBrush"]
        };
        var content = new StackPanel { Spacing = 10 };
        content.Children.Add(combo);
        content.Children.Add(fast);
        content.Children.Add(encrypted);
        content.Children.Add(warning);
        var dialog = new ContentDialog
        {
            Title = "Save to Drive",
            Content = content,
            PrimaryButtonText = "Save",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;
        if (combo.SelectedItem is not SourceDestinationChoice destination) return;
        if (fast.IsChecked == true && fast.IsEnabled)
        {
            _core.SourceSave(source, item.MsgId, destination.Id, item.CopyIdentity);
        }
        else if (encrypted.IsChecked == true && encrypted.IsEnabled)
        {
            _core.SourceSaveEncrypted(source, item.MsgId, destination.Id, item.CopyIdentity);
        }
    }
}
