using System.Collections.ObjectModel;
using System.ComponentModel;
using System.Text.Json;
using System.Text.Json.Serialization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace TDrive.WinUI;

public sealed class UploadBatchFileDto
{
    [JsonPropertyName("key")]
    public string Key { get; set; } = string.Empty;

    [JsonPropertyName("path")]
    public string Path { get; set; } = string.Empty;

    [JsonPropertyName("parent")]
    public string Parent { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("state")]
    public string State { get; set; } = string.Empty;

    [JsonPropertyName("bytes_total")]
    public long BytesTotal { get; set; }

    [JsonPropertyName("bytes_sent")]
    public long BytesSent { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class UploadBatchDto
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("state")]
    public string State { get; set; } = string.Empty;

    [JsonPropertyName("total_files")]
    public int TotalFiles { get; set; }

    [JsonPropertyName("completed_files")]
    public int CompletedFiles { get; set; }

    [JsonPropertyName("failed_files")]
    public int FailedFiles { get; set; }

    [JsonPropertyName("cancelled_files")]
    public int CancelledFiles { get; set; }

    [JsonPropertyName("total_bytes")]
    public long TotalBytes { get; set; }

    [JsonPropertyName("sent_bytes")]
    public long SentBytes { get; set; }

    [JsonPropertyName("bytes_per_sec")]
    public long BytesPerSec { get; set; }

    [JsonPropertyName("files")]
    public List<UploadBatchFileDto> Files { get; set; } = [];
}

public sealed class UploadBatchFileViewModel
{
    public required string Key { get; init; }
    public required string Name { get; init; }
    public required string Path { get; init; }
    public required string State { get; init; }
    public required long BytesTotal { get; init; }
    public required long BytesSent { get; init; }
    public string? Error { get; init; }

    public double ProgressPercent => BytesTotal > 0 ? Math.Clamp(BytesSent * 100.0 / BytesTotal, 0.0, 100.0) : State == "done" ? 100.0 : 0.0;

    public string StatusText
    {
        get
        {
            var state = State switch
            {
                "pending" => "Pending",
                "active" => "Uploading",
                "paused" => "Paused",
                "done" => "Done",
                "failed" => "Failed",
                "cancelled" => "Cancelled",
                _ => State
            };
            return $"{state} · {UnadoptedDto.FormatBytes(BytesSent)} / {UnadoptedDto.FormatBytes(BytesTotal)}";
        }
    }

    public string DetailText => string.IsNullOrWhiteSpace(Error) ? Path : Error;

    public static UploadBatchFileViewModel FromDto(UploadBatchFileDto file) => new()
    {
        Key = file.Key,
        Name = file.Name,
        Path = file.Path,
        State = file.State,
        BytesTotal = file.BytesTotal,
        BytesSent = file.BytesSent,
        Error = file.Error
    };
}

public sealed class UploadBatchViewModel : INotifyPropertyChanged
{
    private const int MaxVisibleFiles = 8;
    private string _state = "waiting";
    private int _totalFiles;
    private int _completedFiles;
    private int _failedFiles;
    private int _cancelledFiles;
    private long _totalBytes;
    private long _sentBytes;
    private long _bytesPerSec;
    private string _firstFileName = string.Empty;
    private int _hiddenFileCount;

    public string Id { get; init; } = string.Empty;
    public ObservableCollection<UploadBatchFileViewModel> Files { get; } = [];

    public string State => _state;
    public bool IsTerminal => _state is "done" or "failed" or "cancelled" or "removed";

    public string Title
    {
        get
        {
            if (_totalFiles == 0) return "Preparing upload batch";
            if (string.IsNullOrWhiteSpace(_firstFileName)) return $"Upload batch · {_totalFiles:N0} file(s)";
            return _totalFiles == 1
                ? $"Uploading {_firstFileName}"
                : $"Uploading {_firstFileName} and {_totalFiles - 1:N0} more";
        }
    }

    public double ProgressPercent => _totalBytes > 0 ? Math.Clamp(_sentBytes * 100.0 / _totalBytes, 0.0, 100.0) : _state == "done" ? 100.0 : 0.0;

    public string StatusText
    {
        get
        {
            var state = _state switch
            {
                "waiting" => "Waiting",
                "active" => "Active",
                "paused" => "Paused",
                "done" => "Done",
                "failed" => "Failed",
                "cancelled" => "Cancelled",
                "removed" => "Removed",
                _ => _state
            };
            var speed = _bytesPerSec > 0 && _state is "active" or "paused"
                ? $" · {UnadoptedDto.FormatBytes(_bytesPerSec)}/s"
                : string.Empty;
            return $"{state} · {_completedFiles:N0}/{_totalFiles:N0} file(s) · {UnadoptedDto.FormatBytes(_sentBytes)} / {UnadoptedDto.FormatBytes(_totalBytes)}{speed}";
        }
    }

    public string DetailText
    {
        get
        {
            var parts = new List<string>();
            if (_failedFiles > 0) parts.Add($"{_failedFiles:N0} failed");
            if (_cancelledFiles > 0) parts.Add($"{_cancelledFiles:N0} cancelled");
            if (_hiddenFileCount > 0) parts.Add($"{_hiddenFileCount:N0} more file(s) not shown");
            return string.Join(" · ", parts);
        }
    }

    public Visibility DetailVisibility => string.IsNullOrWhiteSpace(DetailText) ? Visibility.Collapsed : Visibility.Visible;
    public Visibility CanPause => _state == "active" ? Visibility.Visible : Visibility.Collapsed;
    public Visibility CanResume => _state == "paused" ? Visibility.Visible : Visibility.Collapsed;
    public Visibility CanCancel => _state is "waiting" or "active" or "paused" ? Visibility.Visible : Visibility.Collapsed;
    public Visibility CanRetry => _state == "failed" ? Visibility.Visible : Visibility.Collapsed;

    public void Update(UploadBatchDto batch)
    {
        _state = batch.State;
        _totalFiles = batch.TotalFiles;
        _completedFiles = batch.CompletedFiles;
        _failedFiles = batch.FailedFiles;
        _cancelledFiles = batch.CancelledFiles;
        _totalBytes = batch.TotalBytes;
        _sentBytes = batch.SentBytes;
        _bytesPerSec = batch.BytesPerSec;
        _firstFileName = batch.Files.FirstOrDefault()?.Name ?? string.Empty;

        Files.Clear();
        foreach (var file in batch.Files.Take(MaxVisibleFiles).Select(UploadBatchFileViewModel.FromDto))
        {
            Files.Add(file);
        }
        _hiddenFileCount = Math.Max(0, batch.Files.Count - MaxVisibleFiles);

        OnPropertyChanged(nameof(State));
        OnPropertyChanged(nameof(IsTerminal));
        OnPropertyChanged(nameof(Title));
        OnPropertyChanged(nameof(ProgressPercent));
        OnPropertyChanged(nameof(StatusText));
        OnPropertyChanged(nameof(DetailText));
        OnPropertyChanged(nameof(DetailVisibility));
        OnPropertyChanged(nameof(CanPause));
        OnPropertyChanged(nameof(CanResume));
        OnPropertyChanged(nameof(CanCancel));
        OnPropertyChanged(nameof(CanRetry));
    }

    public event PropertyChangedEventHandler? PropertyChanged;

    private void OnPropertyChanged(string name) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));
}

public sealed partial class MainWindow
{
    private readonly ObservableCollection<UploadBatchViewModel> _uploadBatches = [];
    private readonly Dictionary<string, UploadBatchViewModel> _uploadBatchesById = [];
    private readonly Dictionary<string, HashSet<string>> _uploadBatchFileKeysByBatch = [];
    private readonly HashSet<string> _uploadBatchFileKeys = [];
    private bool _uploadBatchUiInitialized;

    private void EnsureUploadBatchUi()
    {
        if (_uploadBatchUiInitialized) return;
        UploadBatchesListView.ItemsSource = _uploadBatches;
        _uploadBatchUiInitialized = true;
    }

    private void ApplyUploadBatch(JsonElement root)
    {
        if (!root.TryGetProperty("batch", out var batchProp)) return;
        var batch = JsonSerializer.Deserialize<UploadBatchDto>(batchProp.GetRawText());
        if (batch is null || string.IsNullOrWhiteSpace(batch.Id)) return;
        EnsureUploadBatchUi();

        if (batch.State == "removed")
        {
            if (_uploadBatchesById.Remove(batch.Id, out var removedVm)) _uploadBatches.Remove(removedVm);
            RemoveUploadBatchKeyTracking(batch.Id);
            UpdateTransfersHeader();
            return;
        }

        if (!_uploadBatchesById.TryGetValue(batch.Id, out var vm))
        {
            vm = new UploadBatchViewModel { Id = batch.Id };
            _uploadBatchesById[batch.Id] = vm;
            _uploadBatches.Insert(0, vm);
        }
        vm.Update(batch);
        TrackUploadBatchKeys(batch);
        UpdateTransfersHeader();
    }

    private void TrackUploadBatchKeys(UploadBatchDto batch)
    {
        var newKeys = batch.Files.Select(f => f.Key).Where(k => !string.IsNullOrWhiteSpace(k)).ToHashSet();
        if (_uploadBatchFileKeysByBatch.TryGetValue(batch.Id, out var oldKeys))
        {
            foreach (var key in oldKeys.Where(k => !newKeys.Contains(k)).ToList())
            {
                _uploadBatchFileKeys.Remove(key);
            }
            oldKeys.Clear();
            oldKeys.UnionWith(newKeys);
        }
        else
        {
            _uploadBatchFileKeysByBatch[batch.Id] = newKeys.ToHashSet();
        }

        foreach (var key in newKeys)
        {
            _uploadBatchFileKeys.Add(key);
            RemoveBatchFileTransferRow(key);
        }
    }

    private void RemoveUploadBatchKeyTracking(string batchId)
    {
        if (!_uploadBatchFileKeysByBatch.Remove(batchId, out var keys)) return;
        foreach (var key in keys)
        {
            _uploadBatchFileKeys.Remove(key);
        }
    }

    private bool IsKnownBatchUploadTransfer(string transferId)
    {
        if (!transferId.StartsWith("up:", StringComparison.Ordinal)) return false;
        return _uploadBatchFileKeys.Contains(transferId[3..]);
    }

    private void RemoveBatchFileTransferRow(string fileKey)
    {
        var transferId = $"up:{fileKey}";
        if (_transfersById.Remove(transferId, out var vm))
        {
            _transfers.Remove(vm);
        }
    }

    private void PauseUploadBatch_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.PauseUploadBatch(id);
    }

    private void ResumeUploadBatch_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.ResumeUploadBatch(id);
    }

    private void CancelUploadBatch_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.CancelUploadBatch(id);
    }

    private void RetryUploadBatch_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string id }) _core.RetryUploadBatch(id);
    }
}
