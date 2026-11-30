using System.Collections.ObjectModel;
using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private const int ActivityEntryLimit = 500;
    private readonly ObservableCollection<ActivityEntry> _activityEntries = [];
    private readonly HashSet<string> _activityLoggedTransfers = [];
    private Dictionary<string, string> _backupJobStates = [];
    private bool _backupStateSeeded;
    private bool _activityFlyoutOpen;

    private string ActivityPath()
    {
        var root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "tdrive");
        var account = string.IsNullOrWhiteSpace(_activeAccountId) ? "default" : _activeAccountId!;
        foreach (var ch in Path.GetInvalidFileNameChars()) account = account.Replace(ch, '_');
        return Path.Combine(root, "accounts", account, "activity.json");
    }

    private void LoadActivityEntries()
    {
        _activityEntries.Clear();
        try
        {
            var path = ActivityPath();
            if (File.Exists(path))
            {
                var entries = JsonSerializer.Deserialize<List<ActivityEntry>>(File.ReadAllText(path)) ?? [];
                foreach (var entry in entries.OrderByDescending(e => e.Timestamp).Take(ActivityEntryLimit))
                {
                    _activityEntries.Add(entry);
                }
            }
        }
        catch
        {
            _activityEntries.Clear();
        }
        UpdateActivityBadge();
    }

    private void SaveActivityEntries()
    {
        try
        {
            var path = ActivityPath();
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            File.WriteAllText(path, JsonSerializer.Serialize(_activityEntries, new JsonSerializerOptions { WriteIndented = true }));
        }
        catch
        {
        }
    }

    private void LogActivity(string kind, string title, string detail, bool success)
    {
        var entry = new ActivityEntry
        {
            Id = Guid.NewGuid().ToString("N"),
            Kind = kind,
            Title = title,
            Detail = detail,
            Success = success,
            Read = _activityFlyoutOpen,
            Timestamp = DateTimeOffset.Now
        };
        _activityEntries.Insert(0, entry);
        while (_activityEntries.Count > ActivityEntryLimit)
        {
            _activityEntries.RemoveAt(_activityEntries.Count - 1);
        }
        UpdateActivityBadge();
        SaveActivityEntries();
    }

    private void UpdateActivityBadge()
    {
        var unread = _activityEntries.Count(e => !e.Read);
        ActivityUnreadCount.Text = unread > 99 ? "99+" : unread.ToString();
        ActivityUnreadBadge.Visibility = unread > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void MarkActivityRead()
    {
        var changed = false;
        foreach (var entry in _activityEntries.Where(e => !e.Read))
        {
            entry.Read = true;
            changed = true;
        }
        if (changed) SaveActivityEntries();
        UpdateActivityBadge();
    }

    private void ActivityBell_Click(object sender, RoutedEventArgs e) => MarkActivityRead();

    private void ActivityFlyout_Opened(object sender, object e)
    {
        _activityFlyoutOpen = true;
        MarkActivityRead();
    }

    private void ActivityFlyout_Closed(object sender, object e)
    {
        _activityFlyoutOpen = false;
    }

    private void ClearActivity_Click(object sender, RoutedEventArgs e)
    {
        _activityEntries.Clear();
        UpdateActivityBadge();
        SaveActivityEntries();
    }

    private void TapCoreEventForActivity(JsonElement root)
    {
        if (!root.TryGetProperty("event", out var evProp)) return;
        switch (evProp.GetString())
        {
            case "ChannelOpened":
                _backupJobStates = [];
                _backupStateSeeded = false;
                break;
            case "Transfer":
                TapTransferForActivity(root);
                break;
            case "ImportFinished":
                TapImportForActivity(root);
                break;
            case "MountState":
                TapMountForActivity(root);
                break;
            case "BackupStatus":
                TapBackupForActivity(root);
                break;
        }
    }

    private void TapTransferForActivity(JsonElement root)
    {
        var id = root.TryGetProperty("id", out var idEl) ? idEl.GetString() ?? string.Empty : string.Empty;
        var state = root.TryGetProperty("state", out var stateEl) ? stateEl.GetString() ?? string.Empty : string.Empty;
        if (state is not ("done" or "failed") || !_activityLoggedTransfers.Add(id)) return;

        var label = root.TryGetProperty("label", out var labelEl) ? labelEl.GetString() ?? "item" : "item";
        var success = state == "done";
        if (id.StartsWith("up:", StringComparison.Ordinal))
        {
            LogActivity("upload", success ? "Upload completed" : "Upload failed", label, success);
        }
        else if (id.StartsWith("dl:", StringComparison.Ordinal))
        {
            LogActivity("download", success ? "Download completed" : "Download failed", label, success);
        }
        else if (id.StartsWith("backup:", StringComparison.Ordinal))
        {
            LogActivity("backup", success ? "Backup upload completed" : "Backup upload failed", label, success);
        }
    }

    private void TapImportForActivity(JsonElement root)
    {
        var status = root.TryGetProperty("status", out var s) ? s.GetString() ?? "failed" : "failed";
        var uploaded = root.TryGetProperty("files_uploaded", out var u) ? u.GetInt32() : 0;
        var failed = root.TryGetProperty("files_failed", out var f) ? f.GetInt32() : 0;
        var success = status == "done";
        LogActivity("import", success ? "Import completed" : "Import failed", $"{uploaded} uploaded · {failed} failed", success);
    }

    private void TapMountForActivity(JsonElement root)
    {
        var error = root.TryGetProperty("error", out var e) && e.ValueKind == JsonValueKind.String ? e.GetString() : null;
        var dir = root.TryGetProperty("dir", out var d) && d.ValueKind == JsonValueKind.String ? d.GetString() : null;
        if (!string.IsNullOrWhiteSpace(error))
        {
            LogActivity("mount", "Mount operation failed", error, false);
        }
        else if (!string.IsNullOrWhiteSpace(dir))
        {
            LogActivity("mount", "Drive mounted", dir, true);
        }
        else
        {
            LogActivity("mount", "Drive unmounted", string.Empty, true);
        }
    }

    private void TapBackupForActivity(JsonElement root)
    {
        if (!root.TryGetProperty("report", out var report) || !report.TryGetProperty("jobs", out var jobs)) return;
        var seen = new Dictionary<string, string>();
        foreach (var job in jobs.EnumerateArray())
        {
            var key = job.TryGetProperty("key", out var k) ? k.GetString() ?? string.Empty : string.Empty;
            if (key.Length == 0) continue;
            var status = job.TryGetProperty("status", out var st) ? st.GetString() ?? string.Empty : string.Empty;
            var name = job.TryGetProperty("name", out var n) ? n.GetString() ?? key : key;
            var lastError = job.TryGetProperty("last_error", out var le) ? le.GetString() ?? string.Empty : string.Empty;
            seen[key] = status;

            if (!_backupStateSeeded || !_backupJobStates.TryGetValue(key, out var old) || old == status) continue;
            if (status == "complete")
            {
                LogActivity("backup", "Backup completed", name, true);
            }
            else if (status == "error")
            {
                LogActivity("backup", "Backup failed", string.IsNullOrWhiteSpace(lastError) ? name : $"{name} — {lastError}", false);
            }
        }
        _backupJobStates = seen;
        _backupStateSeeded = true;
    }

    private string DescribeObjectForActivity(string id)
    {
        if (_foldersById.TryGetValue(id, out var folder)) return folder.Name;
        if (_filesById.TryGetValue(id, out var file)) return file.Name;
        return id;
    }

    private void LogPendingOpCompleted(string id, PendingOpState op)
    {
        var name = DescribeObjectForActivity(id);
        switch (op.Kind)
        {
            case PendingOpKind.Delete:
                LogActivity("delete", "Delete completed", name, true);
                break;
            case PendingOpKind.Rename:
                LogActivity("rename", "Rename completed", string.IsNullOrWhiteSpace(op.ExpectedName) ? name : $"{name} → {op.ExpectedName}", true);
                break;
            case PendingOpKind.Move:
                LogActivity("move", "Move completed", name, true);
                break;
            case PendingOpKind.Copy:
                LogActivity("copy", "Copy completed", name, true);
                break;
        }
    }

    private void LogPendingOpExpired(string id, PendingOpState op)
    {
        var name = DescribeObjectForActivity(id);
        var action = op.Kind switch
        {
            PendingOpKind.Delete => "delete",
            PendingOpKind.Rename => "rename",
            PendingOpKind.Move => "move",
            _ => "copy"
        };
        LogActivity(action, $"{char.ToUpperInvariant(action[0]) + action[1..]} was not confirmed", name, false);
    }
}
