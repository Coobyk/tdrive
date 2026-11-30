using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;

namespace TDrive.WinUI;

public sealed class NativeCore : IDisposable
{
    private const string DllName = "tdrive_core.dll";

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_version();

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_load_config();

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_save_config(byte[] jsonUtf8);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_spawn();

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_dispatch(byte[] jsonUtf8);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_poll(int timeoutMs);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_update_verify_manifest(byte[] manifestJsonUtf8, byte[] currentVersionUtf8, byte[] preferredKindsJsonUtf8);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_update_verify_artifact(byte[] pathUtf8, byte[] expectedSha256Utf8, ulong expectedSize);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_update_begin_rollback(byte[] installDirUtf8, byte[] currentVersionUtf8, byte[] newVersionUtf8);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_update_startup_handshake(byte[] currentVersionUtf8);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_update_mark_success(byte[] currentVersionUtf8);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr tdrive_core_update_launch_rollback(uint pid);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern void tdrive_core_shutdown();

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    private static extern void tdrive_core_free_string(IntPtr ptr);

    private readonly CancellationTokenSource _cts = new();
    private Task? _pollTask;
    private bool _disposed;

    public event Action<JsonDocument>? EventReceived;

    private static byte[] ToUtf8NullTerminated(string s)
    {
        var bytes = Encoding.UTF8.GetBytes(s);
        var buf = new byte[bytes.Length + 1];
        Buffer.BlockCopy(bytes, 0, buf, 0, bytes.Length);
        return buf;
    }

    private static string? TakeOwnedString(IntPtr ptr)
    {
        if (ptr == IntPtr.Zero) return null;
        try
        {
            return Marshal.PtrToStringUTF8(ptr);
        }
        finally
        {
            tdrive_core_free_string(ptr);
        }
    }

    public static string Version()
    {
        var ptr = tdrive_core_version();
        return ptr == IntPtr.Zero ? "unknown" : (Marshal.PtrToStringUTF8(ptr) ?? "unknown");
    }

    private static (bool Ok, string? Error, string? Json) ParseResponseWithJson(string? raw)
    {
        if (string.IsNullOrEmpty(raw)) return (false, "empty response from tdrive_core", null);
        try
        {
            using var doc = JsonDocument.Parse(raw);
            var ok = doc.RootElement.TryGetProperty("ok", out var okProp) && okProp.GetBoolean();
            var err = doc.RootElement.TryGetProperty("err", out var errProp) ? errProp.GetString() : null;
            return (ok, err, ok ? raw : null);
        }
        catch (Exception ex)
        {
            return (false, $"invalid response from tdrive_core: {ex.Message}", null);
        }
    }

    public static (bool Ok, string? Error, string? Json) UpdateVerifyManifest(
        string manifestJson,
        string currentVersion,
        IEnumerable<string> preferredKinds)
    {
        var kindsJson = JsonSerializer.Serialize(preferredKinds.ToArray());
        var raw = TakeOwnedString(tdrive_core_update_verify_manifest(
            ToUtf8NullTerminated(manifestJson),
            ToUtf8NullTerminated(currentVersion),
            ToUtf8NullTerminated(kindsJson)));
        return ParseResponseWithJson(raw);
    }

    public static (bool Ok, string? Error) UpdateVerifyArtifact(string path, string expectedSha256, long expectedSize)
    {
        if (expectedSize < 0) return (false, "negative expected artifact size");
        var raw = TakeOwnedString(tdrive_core_update_verify_artifact(
            ToUtf8NullTerminated(path),
            ToUtf8NullTerminated(expectedSha256),
            (ulong)expectedSize));
        return ParseStatus(raw);
    }

    public static (bool Ok, string? Error) UpdateBeginRollback(string installDir, string currentVersion, string newVersion)
    {
        var raw = TakeOwnedString(tdrive_core_update_begin_rollback(
            ToUtf8NullTerminated(installDir),
            ToUtf8NullTerminated(currentVersion),
            ToUtf8NullTerminated(newVersion)));
        return ParseStatus(raw);
    }

    public static (bool Ok, string? Error, string? Json) UpdateStartupHandshake(string currentVersion)
    {
        var raw = TakeOwnedString(tdrive_core_update_startup_handshake(ToUtf8NullTerminated(currentVersion)));
        return ParseResponseWithJson(raw);
    }

    public static (bool Ok, string? Error) UpdateMarkSuccess(string currentVersion)
    {
        var raw = TakeOwnedString(tdrive_core_update_mark_success(ToUtf8NullTerminated(currentVersion)));
        return ParseStatus(raw);
    }

    public static (bool Ok, string? Error) UpdateLaunchRollback(int pid)
    {
        var raw = TakeOwnedString(tdrive_core_update_launch_rollback(unchecked((uint)pid)));
        return ParseStatus(raw);
    }

    public static (AppConfigDto? Config, string? Error) LoadConfig()
    {
        var raw = TakeOwnedString(tdrive_core_load_config());
        if (string.IsNullOrEmpty(raw)) return (null, "empty response");
        using var doc = JsonDocument.Parse(raw);
        var root = doc.RootElement;
        if (!root.GetProperty("ok").GetBoolean())
        {
            return (null, root.TryGetProperty("err", out var err) ? err.GetString() : "unknown error");
        }
        if (root.TryGetProperty("config", out var cfgEl) && cfgEl.ValueKind == JsonValueKind.Object)
        {
            var cfg = JsonSerializer.Deserialize<AppConfigDto>(cfgEl.GetRawText());
            return (cfg, null);
        }
        return (null, null);
    }

    public static (bool Ok, string? Error) SaveConfig(AppConfigDto config)
    {
        var json = JsonSerializer.Serialize(config);
        var raw = TakeOwnedString(tdrive_core_save_config(ToUtf8NullTerminated(json)));
        return ParseStatus(raw);
    }

    public (bool Ok, string? Error) Start()
    {
        var raw = TakeOwnedString(tdrive_core_spawn());
        var status = ParseStatus(raw);
        if (!status.Ok) return status;

        _pollTask ??= Task.Run(PollLoop, _cts.Token);
        return (true, null);
    }

    private void PollLoop()
    {
        while (!_cts.IsCancellationRequested)
        {
            var raw = TakeOwnedString(tdrive_core_poll(100));
            if (string.IsNullOrEmpty(raw)) continue;
            try
            {
                var doc = JsonDocument.Parse(raw);
                EventReceived?.Invoke(doc);
            }
            catch
            {
                // Ignore malformed event payloads rather than killing the pump.
            }
        }
    }

    public (bool Ok, string? Error) Dispatch(object payload)
    {
        var json = JsonSerializer.Serialize(payload);
        var raw = TakeOwnedString(tdrive_core_dispatch(ToUtf8NullTerminated(json)));
        return ParseStatus(raw);
    }

    private static (bool Ok, string? Error) ParseStatus(string? raw)
    {
        if (string.IsNullOrEmpty(raw)) return (false, "empty response from tdrive_core");
        using var doc = JsonDocument.Parse(raw);
        var ok = doc.RootElement.TryGetProperty("ok", out var okProp) && okProp.GetBoolean();
        var err = doc.RootElement.TryGetProperty("err", out var errProp) ? errProp.GetString() : null;
        return (ok, err);
    }

    public void Connect(int apiId, string apiHash) =>
        Dispatch(new { cmd = "Connect", api_id = apiId, api_hash = apiHash });

    public void RequestCode(string phone) => Dispatch(new { cmd = "RequestCode", phone });
    public void SubmitCode(string code) => Dispatch(new { cmd = "SubmitCode", code });
    public void SubmitPassword(string password) => Dispatch(new { cmd = "SubmitPassword", password });
    public void ListChannels() => Dispatch(new { cmd = "ListChannels" });
    public void CreateChannel(string title) => Dispatch(new { cmd = "CreateChannel", title });
    public void CreateSharedChannel(string title, bool requireApproval = false) =>
        Dispatch(new { cmd = "CreateSharedChannel", title, require_approval = requireApproval });
    public void ExportInvite(bool requireApproval) =>
        Dispatch(new { cmd = "ExportInvite", require_approval = requireApproval });
    public void ListJoinRequests() => Dispatch(new { cmd = "ListJoinRequests" });
    public void HideJoinRequest(long userId, long accessHash, bool approve) =>
        Dispatch(new { cmd = "HideJoinRequest", user_id = userId, access_hash = accessHash, approve });
    public void LeaveChannel(long id, long accessHash) =>
        Dispatch(new { cmd = "LeaveChannel", id, access_hash = accessHash });

    public void OpenChannel(ChannelDto ch) => Dispatch(new
    {
        cmd = "OpenChannel",
        id = ch.Id,
        access_hash = ch.AccessHash,
        title = ch.Title,
        kind = ch.Kind
    });

    public void Sync() => Dispatch(new { cmd = "Sync" });
    public void UploadItems(IEnumerable<string> items, string parent, string? wrap = null) =>
        Dispatch(new { cmd = "UploadItems", items = items.ToArray(), parent, wrap });
    public void UploadArchive(IEnumerable<string> items, string name, string parent, string? password = null) =>
        Dispatch(new { cmd = "UploadArchive", items = items.ToArray(), name, parent, password });
    public void PlanImport(string id, IEnumerable<string> paths, string parent, bool extractArchives) =>
        Dispatch(new { cmd = "PlanImport", id, paths = paths.ToArray(), parent, extract_archives = extractArchives });
    public void ImportArchive(string path, string parent, string mode, string folderPolicy, string filePolicy) =>
        Dispatch(new { cmd = "ImportArchive", path, parent, mode, folder_policy = folderPolicy, file_policy = filePolicy });
    public void PauseUploadBatch(string id) => Dispatch(new { cmd = "PauseUploadBatch", id });
    public void ResumeUploadBatch(string id) => Dispatch(new { cmd = "ResumeUploadBatch", id });
    public void CancelUploadBatch(string id) => Dispatch(new { cmd = "CancelUploadBatch", id });
    public void RemoveUploadBatch(string id) => Dispatch(new { cmd = "RemoveUploadBatch", id });
    public void RetryUploadBatch(string id) => Dispatch(new { cmd = "RetryUploadBatch", id });
    public void Download(string fileId, string dest) =>
        Dispatch(new { cmd = "Download", file_id = fileId, dest });
    public void Mkdir(string parent, string name) => Dispatch(new { cmd = "Mkdir", parent, name });
    public void MkdirId(string id, string parent, string name) => Dispatch(new { cmd = "MkdirId", id, parent, name });
    public void Rename(string obj, string name) => Dispatch(new { cmd = "Rename", obj, name });
    public void Move(string obj, string parent) => Dispatch(new { cmd = "Move", obj, parent });
    public void Copy(string obj, string parent) => Dispatch(new { cmd = "Copy", obj, parent });
    public void Delete(string obj) => Dispatch(new { cmd = "Delete", obj });
    public void Restore(string obj) => Dispatch(new { cmd = "Restore", obj });
    public void Purge(string obj) => Dispatch(new { cmd = "Purge", obj });
    public void EmptyTrash() => Dispatch(new { cmd = "EmptyTrash" });
    public void OptimizeDrive() => Dispatch(new { cmd = "OptimizeDrive" });
    public void OptimizeApply() => Dispatch(new { cmd = "OptimizeApply" });
    public void CancelTransfer(string id) => Dispatch(new { cmd = "Cancel", id });
    public void PauseTransfer(string id) => Dispatch(new { cmd = "Pause", id });
    public void ResumeTransfer(string id) => Dispatch(new { cmd = "Resume", id });
    public void ResumeUploads() => Dispatch(new { cmd = "ResumeUploads" });
    public void SetUploadLimit(int n) => Dispatch(new { cmd = "SetUploadLimit", n });
    public void UnlockVault(string password) => Dispatch(new { cmd = "Unlock", password });
    public void LockVault() => Dispatch(new { cmd = "Lock" });
    public void EnableEncryption(string password, string hint) =>
        Dispatch(new { cmd = "EnableEncryption", password, hint });
    public void JoinInvite(string link) => Dispatch(new { cmd = "JoinInvite", link });
    public void FetchThumbnail(string fileId) => Dispatch(new { cmd = "FetchThumbnail", file_id = fileId });
    public void FetchGalleryPage(string requestId, string filter, string? cursor, int limit) =>
        Dispatch(new { cmd = "GalleryPage", request_id = requestId, filter, cursor, limit });
    public void FetchPreview(string fileId) => Dispatch(new { cmd = "FetchPreview", file_id = fileId });
    public void Adopt(long msgId, string parent) => Dispatch(new { cmd = "Adopt", msg_id = msgId, parent });
    public void Stream(string obj) => Dispatch(new { cmd = "Stream", obj });
    public void GetPlaybackPosition(long driveId, string objectId) =>
        Dispatch(new { cmd = "GetPlaybackPosition", drive_id = driveId, object_id = objectId });
    public void SetPlaybackPosition(long driveId, string objectId, double positionSeconds, double durationSeconds) =>
        Dispatch(new
        {
            cmd = "SetPlaybackPosition",
            drive_id = driveId,
            object_id = objectId,
            position_seconds = positionSeconds,
            duration_seconds = durationSeconds
        });
    public void Mount(string dir) => Dispatch(new { cmd = "Mount", dir });
    public void Unmount() => Dispatch(new { cmd = "Unmount" });
    public void BackupAddSource(string path, string? name = null) =>
        Dispatch(new { cmd = "BackupAddSource", path, name });
    public void BackupRemoveSource(string sourceId) =>
        Dispatch(new { cmd = "BackupRemoveSource", source_id = sourceId });
    public void BackupConfigure(bool enabled, bool photos, bool videos, string destinationParent) =>
        Dispatch(new { cmd = "BackupConfigure", enabled, photos, videos, destination_parent = destinationParent });
    public void BackupPause() => Dispatch(new { cmd = "BackupPause" });
    public void BackupResume() => Dispatch(new { cmd = "BackupResume" });
    public void BackupRetry(string? key = null) => Dispatch(new { cmd = "BackupRetry", key });
    public void BackupStatus() => Dispatch(new { cmd = "BackupStatus" });
    public void ListAccounts() => Dispatch(new { cmd = "ListAccounts" });
    public void SwitchAccount(string id) => Dispatch(new { cmd = "SwitchAccount", id });
    public void AddAccount() => Dispatch(new { cmd = "AddAccount" });
    public void RemoveAccount(string id) => Dispatch(new { cmd = "RemoveAccount", id });
    public void SignOut() => Dispatch(new { cmd = "SignOut" });

    public void SourceCandidates() => Dispatch(new { cmd = "SourceCandidates" });
    public void SourcesList() => Dispatch(new { cmd = "SourcesList" });
    public void SourceConnect(SourceCandidateDto candidate) => Dispatch(new
    {
        cmd = "SourceConnect",
        kind = candidate.Kind,
        id = candidate.Id,
        access_hash = candidate.AccessHash
    });
    public void SourceConnectPublic(string input) => Dispatch(new { cmd = "SourceConnectPublic", input });
    public void SourceDisconnect(SourceConnectionDto source) => Dispatch(new
    {
        cmd = "SourceDisconnect",
        kind = source.Kind,
        id = source.Id,
        generation = source.Generation
    });
    public void SourceGroupSave(string? groupId, string name) => Dispatch(new
    {
        cmd = "SourceGroupSave",
        group_id = groupId,
        name
    });
    public void SourceGroupDelete(string groupId) => Dispatch(new { cmd = "SourceGroupDelete", group_id = groupId });
    public void SourceMoveGroup(SourceConnectionDto source, string? groupId) => Dispatch(new
    {
        cmd = "SourceMoveGroup",
        kind = source.Kind,
        id = source.Id,
        generation = source.Generation,
        group_id = groupId
    });
    public void SourceBrowse(
        SourceConnectionDto source,
        long offsetId,
        int limit,
        string mediaKind,
        string query,
        long topicId) => Dispatch(new
    {
        cmd = "SourceBrowse",
        kind = source.Kind,
        id = source.Id,
        generation = source.Generation,
        offset_id = offsetId,
        limit,
        media_kind = mediaKind,
        query,
        topic_id = topicId
    });
    public void SourceTopics(
        SourceConnectionDto source,
        string query,
        long offsetDate,
        long offsetId,
        long offsetTopic,
        int limit) => Dispatch(new
    {
        cmd = "SourceTopics",
        kind = source.Kind,
        id = source.Id,
        generation = source.Generation,
        query,
        offset_date = offsetDate,
        offset_id = offsetId,
        offset_topic = offsetTopic,
        limit
    });
    public void SourceStream(SourceConnectionDto source, long msgId) => Dispatch(new
    {
        cmd = "SourceStream",
        kind = source.Kind,
        id = source.Id,
        generation = source.Generation,
        msg_id = msgId
    });
    public void SourceSave(SourceConnectionDto source, long msgId, string parent, string identity) => Dispatch(new
    {
        cmd = "SourceSave",
        kind = source.Kind,
        id = source.Id,
        generation = source.Generation,
        msg_id = msgId,
        parent,
        identity
    });
    public void SourceSaveEncrypted(SourceConnectionDto source, long msgId, string parent, string identity) => Dispatch(new
    {
        cmd = "SourceSaveEncrypted",
        kind = source.Kind,
        id = source.Id,
        generation = source.Generation,
        msg_id = msgId,
        parent,
        identity
    });

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        _cts.Cancel();
        try { _pollTask?.Wait(TimeSpan.FromMilliseconds(300)); } catch { }
        tdrive_core_shutdown();
        _cts.Dispose();
    }
}
