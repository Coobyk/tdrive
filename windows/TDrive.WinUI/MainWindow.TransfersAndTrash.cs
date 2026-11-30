using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private void UpdateTransfersHeader()
    {
        var activeCount = _transfers.Count(t => t.State is "active" or "paused")
            + _uploadBatches.Count(b => b.State is "waiting" or "active" or "paused");
        var batchText = _expectedUploads > 0
            ? $" · {Math.Min(_uploadsDone, _expectedUploads)} of {_expectedUploads} upload(s)"
            : string.Empty;
        var groupedText = _uploadBatches.Count > 0 ? $" · {_uploadBatches.Count} batch(es)" : string.Empty;
        TransfersHeaderText.Text = activeCount > 0
            ? $"Transfers ({activeCount} active{batchText}{groupedText})"
            : $"Transfers ({_transfers.Count + _uploadBatches.Count}{batchText}{groupedText})";
        TransfersExpander.Visibility = _transfers.Count + _uploadBatches.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        UploadBatchesHeader.Visibility = _uploadBatches.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        UploadBatchesListView.Visibility = _uploadBatches.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        IndividualTransfersHeader.Visibility = _uploadBatches.Count > 0 && _transfers.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private async Task FadeCompletedTransferAsync(string id)
    {
        await Task.Delay(TimeSpan.FromSeconds(4));
        DispatcherQueue.TryEnqueue(() =>
        {
            if (!_transfersById.TryGetValue(id, out var vm) || vm.State is not ("done" or "failed")) return;
            _transfersById.Remove(id);
            _transfers.Remove(vm);
            UpdateTransfersHeader();
        });
    }

    private void PauseAllTransfers_Click(object sender, RoutedEventArgs e)
    {
        foreach (var transfer in _transfers.Where(t => t.State == "active").ToList())
        {
            _core.PauseTransfer(transfer.Id);
        }
        foreach (var batch in _uploadBatches.Where(b => b.State == "active").ToList())
        {
            _core.PauseUploadBatch(batch.Id);
        }
    }

    private void ResumeAllTransfers_Click(object sender, RoutedEventArgs e)
    {
        foreach (var transfer in _transfers.Where(t => t.State == "paused").ToList())
        {
            _core.ResumeTransfer(transfer.Id);
        }
        foreach (var batch in _uploadBatches.Where(b => b.State == "paused").ToList())
        {
            _core.ResumeUploadBatch(batch.Id);
        }
    }

    private void RestoreTrashSelection_Click(object sender, RoutedEventArgs e)
    {
        var selected = TrashListView.SelectedItems.OfType<TrashDto>().ToList();
        foreach (var item in selected)
        {
            _core.Restore(item.ObjectId);
        }
        if (selected.Count > 0)
        {
            MarkPending(selected.Select(x => x.ObjectId), PendingOpKind.Copy);
        }
    }

    private async void PurgeTrashSelection_Click(object sender, RoutedEventArgs e)
    {
        var selected = TrashListView.SelectedItems.OfType<TrashDto>().ToList();
        if (selected.Count == 0) return;
        var dialog = new ContentDialog
        {
            Title = "Purge selected items?",
            Content = $"Permanently delete {selected.Count} selected item(s)? This cannot be undone.",
            PrimaryButtonText = "Purge",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;
        foreach (var item in selected)
        {
            _core.Purge(item.ObjectId);
        }
        MarkPending(selected.Select(x => x.ObjectId), PendingOpKind.Delete);
    }
}
