//! Windows native FFI bridge (`tdrive_core.dll`) for the WinUI 3 frontend.
//!
//! Reuses the desktop Rust engine (`tdrive::tg`, `tdrive::config`, `tdrive::project`)
//! directly with zero duplicated protocol, crypto, or sync logic, exposing a thin
//! JSON-in / JSON-out C ABI.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tdrive::archive::{
    ArchiveImportMode, FileCollisionPolicy, FolderCollisionPolicy, ImportCompletionStatus,
    ImportFailure, ImportPhase, ImportPlan,
};
use tdrive::config::{self, AppConfig, InstanceLock};
use tdrive::playback::PlaybackPosition;
use tdrive::project::{
    FileEntry, FolderEntry, MediaFilter, Namespace, TrashEntry, UnadoptedEntry,
};
use tdrive::sources::{SourceCandidate, SourceConnection, SourceMediaPage, SourceOrganization, SourcePeerKind, SourceTopicPage};
use tdrive::tg::{self, ChannelInfo, Command, DriveKind, Event, TransferState};
use tdrive::update_manifest::{
    load_trust_store, save_trust_store, select_artifact, verify_file_digest, verify_manifest_json,
};
use tdrive::update_rollback::{
    begin_update, default_update_root, evaluate_startup, launch_rollback, mark_startup_success,
    trust_store_path,
};
use tdrive::upload_queue::{UploadBatchFile, UploadBatchState, UploadFileState};

struct CoreRuntime {
    tx: tokio::sync::mpsc::UnboundedSender<Command>,
    rx: Mutex<mpsc::Receiver<Event>>,
    event_tx: mpsc::Sender<Event>,
    _lock: Mutex<Option<InstanceLock>>,
}

static RUNTIME: OnceLock<CoreRuntime> = OnceLock::new();
static VERSION_CSTR: OnceLock<CString> = OnceLock::new();

fn into_c_string(s: String) -> *mut c_char {
    let sanitized = s.replace('\0', " ");
    CString::new(sanitized)
        .unwrap_or_else(|_| CString::new("{\"ok\":false,\"err\":\"invalid string\"}").unwrap())
        .into_raw()
}

fn ok_json() -> *mut c_char {
    into_c_string("{\"ok\":true}".to_string())
}

fn err_json(msg: impl std::fmt::Display) -> *mut c_char {
    into_c_string(serde_json::json!({ "ok": false, "err": msg.to_string() }).to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveKindDto {
    Broadcast,
    Megagroup,
}

impl From<DriveKind> for DriveKindDto {
    fn from(k: DriveKind) -> Self {
        match k {
            DriveKind::Personal => Self::Broadcast,
            DriveKind::Shared => Self::Megagroup,
        }
    }
}

impl From<DriveKindDto> for DriveKind {
    fn from(k: DriveKindDto) -> Self {
        match k {
            DriveKindDto::Broadcast => DriveKind::Personal,
            DriveKindDto::Megagroup => DriveKind::Shared,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelDto {
    pub id: i64,
    pub access_hash: i64,
    pub title: String,
    pub kind: DriveKindDto,
    pub is_personal: bool,
}

impl From<ChannelInfo> for ChannelDto {
    fn from(c: ChannelInfo) -> Self {
        Self {
            id: c.id,
            access_hash: c.access_hash,
            title: c.title,
            is_personal: c.kind.is_personal(),
            kind: c.kind.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JoinRequestInfoDto {
    pub user_id: i64,
    pub access_hash: i64,
    pub display_name: String,
    pub username: String,
    pub requested_at: i64,
    pub about: String,
}

impl From<tg::JoinRequestInfo> for JoinRequestInfoDto {
    fn from(r: tg::JoinRequestInfo) -> Self {
        Self {
            user_id: r.user_id,
            access_hash: r.access_hash,
            display_name: r.display_name,
            username: r.username,
            requested_at: r.requested_at,
            about: r.about,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountDto {
    pub id: String,
    pub label: String,
    pub drives: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FolderDto {
    pub id: String,
    pub name: String,
    pub parent: String,
    pub tombstoned: bool,
    pub revision: i64,
}

impl From<&FolderEntry> for FolderDto {
    fn from(f: &FolderEntry) -> Self {
        Self {
            id: f.id.clone(),
            name: f.name.clone(),
            parent: f.parent.clone(),
            tombstoned: f.tombstoned,
            revision: f.revision,
        }
    }
}

fn is_image_ext(name: &str) -> bool {
    tdrive::project::is_media_photo(name)
}

fn is_video_ext(name: &str) -> bool {
    tdrive::project::is_media_video(name)
}

#[derive(Debug, Clone, Serialize)]
pub struct FileDto {
    pub id: String,
    pub msg_id: i64,
    pub name: String,
    pub size: i64,
    pub logical_size: i64,
    pub parent: String,
    pub upload_time: i64,
    pub tombstoned: bool,
    pub encrypted: bool,
    pub part_count: i32,
    pub revision: i64,
    pub has_thumb: bool,
    pub has_preview: bool,
    pub is_image: bool,
    pub is_video: bool,
}

impl FileDto {
    fn from_entry(f: &FileEntry, ns: &Namespace) -> Self {
        let rend = ns.renditions.get(&f.id);
        let has_thumb = rend.is_some_and(|m| m.contains_key("thumb"));
        let has_preview = rend.is_some_and(|m| m.contains_key("preview"));
        Self {
            id: f.id.clone(),
            msg_id: f.msg_id,
            name: f.name.clone(),
            size: f.size,
            logical_size: f.logical_size(),
            parent: f.parent.clone(),
            upload_time: f.upload_time,
            tombstoned: f.tombstoned,
            encrypted: f.encrypted,
            part_count: f.part_count,
            revision: f.revision,
            has_thumb,
            has_preview,
            is_image: is_image_ext(&f.name),
            is_video: is_video_ext(&f.name),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TrashDto {
    pub object_id: String,
    pub is_folder: bool,
    pub original_parent: String,
    pub original_name: String,
    pub deleted_at: i64,
    pub purge_after: i64,
}

impl From<&TrashEntry> for TrashDto {
    fn from(t: &TrashEntry) -> Self {
        Self {
            object_id: t.object_id.clone(),
            is_folder: t.is_folder,
            original_parent: t.original_parent.clone(),
            original_name: t.original_name.clone(),
            deleted_at: t.deleted_at,
            purge_after: t.purge_after,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UnadoptedDto {
    pub msg_id: i64,
    pub name: String,
    pub size: i64,
    pub sender_id: i64,
    pub date: i64,
}

impl From<&UnadoptedEntry> for UnadoptedDto {
    fn from(u: &UnadoptedEntry) -> Self {
        Self {
            msg_id: u.msg_id,
            name: u.name.clone(),
            size: u.size,
            sender_id: u.sender_id,
            date: u.date,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveImportModeDto {
    UploadAsIs,
    Extract,
}

impl Default for ArchiveImportModeDto {
    fn default() -> Self {
        Self::Extract
    }
}

impl From<ArchiveImportModeDto> for ArchiveImportMode {
    fn from(mode: ArchiveImportModeDto) -> Self {
        match mode {
            ArchiveImportModeDto::UploadAsIs => Self::UploadAsIs,
            ArchiveImportModeDto::Extract => Self::Extract,
        }
    }
}

fn batch_state_str(state: UploadBatchState) -> &'static str {
    state.as_str()
}

fn file_state_str(state: UploadFileState) -> &'static str {
    state.as_str()
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadBatchFileDto {
    pub key: String,
    pub path: String,
    pub parent: String,
    pub name: String,
    pub state: &'static str,
    pub bytes_total: i64,
    pub bytes_sent: i64,
    pub error: Option<String>,
}

impl From<UploadBatchFile> for UploadBatchFileDto {
    fn from(f: UploadBatchFile) -> Self {
        Self {
            key: f.key,
            path: f.path.to_string_lossy().into_owned(),
            parent: f.parent,
            name: f.name,
            state: file_state_str(f.state),
            bytes_total: f.bytes_total,
            bytes_sent: f.bytes_sent,
            error: f.error,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderCollisionPolicyDto {
    Numbered,
    Merge,
}

impl Default for FolderCollisionPolicyDto {
    fn default() -> Self {
        Self::Numbered
    }
}

impl From<FolderCollisionPolicyDto> for FolderCollisionPolicy {
    fn from(policy: FolderCollisionPolicyDto) -> Self {
        match policy {
            FolderCollisionPolicyDto::Numbered => Self::Numbered,
            FolderCollisionPolicyDto::Merge => Self::Merge,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCollisionPolicyDto {
    Skip,
    KeepBoth,
}

impl Default for FileCollisionPolicyDto {
    fn default() -> Self {
        Self::KeepBoth
    }
}

impl From<FileCollisionPolicyDto> for FileCollisionPolicy {
    fn from(policy: FileCollisionPolicyDto) -> Self {
        match policy {
            FileCollisionPolicyDto::Skip => Self::Skip,
            FileCollisionPolicyDto::KeepBoth => Self::KeepBoth,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadBatchDto {
    pub id: String,
    pub state: &'static str,
    pub total_files: usize,
    pub completed_files: usize,
    pub failed_files: usize,
    pub cancelled_files: usize,
    pub total_bytes: i64,
    pub sent_bytes: i64,
    pub bytes_per_sec: i64,
    pub files: Vec<UploadBatchFileDto>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd")]
pub enum CommandDto {
    Connect {
        api_id: i32,
        api_hash: String,
    },
    RequestCode {
        phone: String,
    },
    SubmitCode {
        code: String,
    },
    SubmitPassword {
        password: String,
    },
    ListChannels,
    CreateChannel {
        title: String,
    },
    CreateSharedChannel {
        title: String,
        #[serde(default)]
        require_approval: bool,
    },
    ExportInvite {
        #[serde(default)]
        require_approval: bool,
    },
    ListJoinRequests,
    HideJoinRequest {
        user_id: i64,
        access_hash: i64,
        approve: bool,
    },
    LeaveChannel {
        id: i64,
        access_hash: i64,
    },
    EmptyTrash,
    OptimizeDrive,
    OptimizeApply,
    OpenChannel {
        id: i64,
        access_hash: i64,
        title: String,
        kind: DriveKindDto,
    },
    Sync,
    LiveSync,
    Upload {
        path: String,
        parent: String,
    },
    UploadItems {
        items: Vec<String>,
        parent: String,
        #[serde(default)]
        wrap: Option<String>,
    },
    PauseUploadBatch {
        id: String,
    },
    ResumeUploadBatch {
        id: String,
    },
    CancelUploadBatch {
        id: String,
    },
    RemoveUploadBatch {
        id: String,
    },
    RetryUploadBatch {
        id: String,
    },
    UploadArchive {
        items: Vec<String>,
        name: String,
        parent: String,
        #[serde(default)]
        password: Option<String>,
    },
    ImportArchive {
        path: String,
        parent: String,
        #[serde(default)]
        mode: ArchiveImportModeDto,
        #[serde(default)]
        folder_policy: FolderCollisionPolicyDto,
        #[serde(default)]
        file_policy: FileCollisionPolicyDto,
    },
    PlanImport {
        id: String,
        paths: Vec<String>,
        parent: String,
        extract_archives: bool,
    },
    SetUploadLimit {
        n: usize,
    },
    ResumeUploads,
    Download {
        file_id: String,
        dest: String,
    },
    Mkdir {
        parent: String,
        name: String,
    },
    MkdirId {
        id: String,
        parent: String,
        name: String,
    },
    Rename {
        obj: String,
        name: String,
    },
    Move {
        obj: String,
        parent: String,
    },
    Copy {
        obj: String,
        parent: String,
    },
    Delete {
        obj: String,
    },
    Restore {
        obj: String,
    },
    Purge {
        obj: String,
    },
    Cancel {
        id: String,
    },
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    Unlock {
        password: String,
    },
    Lock,
    EnableEncryption {
        password: String,
        #[serde(default)]
        hint: String,
    },
    JoinInvite {
        link: String,
    },
    FetchThumbnail {
        file_id: String,
    },
    GalleryPage {
        request_id: String,
        filter: MediaFilter,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default = "default_gallery_limit")]
        limit: usize,
    },
    FetchPreview {
        file_id: String,
    },
    Adopt {
        msg_id: i64,
        parent: String,
    },
    Stream {
        obj: String,
    },
    GetPlaybackPosition {
        drive_id: i64,
        object_id: String,
    },
    SetPlaybackPosition {
        drive_id: i64,
        object_id: String,
        position_seconds: f64,
        duration_seconds: f64,
    },
    Mount {
        dir: String,
    },
    Unmount,
    BackupPhotos {
        paths: Vec<String>,
    },
    BackupAddSource {
        path: String,
        #[serde(default)]
        name: Option<String>,
    },
    BackupRemoveSource {
        source_id: String,
    },
    BackupConfigure {
        enabled: bool,
        photos: bool,
        videos: bool,
        #[serde(default)]
        destination_parent: String,
    },
    BackupPause,
    BackupResume,
    BackupRetry {
        #[serde(default)]
        key: Option<String>,
    },
    BackupStatus,
    WatchBackup {
        dir: String,
    },
    AddSyncPair {
        local: String,
        remote: String,
    },
    SignOut,
    ListAccounts,
    SwitchAccount {
        id: String,
    },
    AddAccount,
    RemoveAccount {
        id: String,
    },
    SourceCandidates,
    SourcesList,
    SourceConnect {
        kind: SourcePeerKind,
        id: i64,
        #[serde(default)]
        access_hash: i64,
    },
    SourceConnectPublic {
        input: String,
    },
    SourceDisconnect {
        kind: SourcePeerKind,
        id: i64,
        generation: String,
    },
    SourceGroupSave {
        #[serde(default)]
        group_id: Option<String>,
        name: String,
    },
    SourceGroupDelete {
        group_id: String,
    },
    SourceMoveGroup {
        kind: SourcePeerKind,
        id: i64,
        generation: String,
        #[serde(default)]
        group_id: Option<String>,
    },
    SourceBrowse {
        kind: SourcePeerKind,
        id: i64,
        generation: String,
        #[serde(default)]
        offset_id: i64,
        #[serde(default = "default_source_limit")]
        limit: usize,
        #[serde(default)]
        media_kind: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        topic_id: i64,
    },
    SourceTopics {
        kind: SourcePeerKind,
        id: i64,
        generation: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset_date: i64,
        #[serde(default)]
        offset_id: i64,
        #[serde(default)]
        offset_topic: i64,
        #[serde(default = "default_source_limit")]
        limit: usize,
    },
    SourceStream {
        kind: SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
    },
    SourceSave {
        kind: SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
        parent: String,
        identity: String,
    },
    SourceSaveEncrypted {
        kind: SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
        parent: String,
        identity: String,
    },
}

fn default_source_limit() -> usize {
    50
}

fn default_gallery_limit() -> usize {
    128
}

impl From<CommandDto> for Command {
    fn from(dto: CommandDto) -> Self {
        match dto {
            CommandDto::Connect { api_id, api_hash } => Command::Connect { api_id, api_hash },
            CommandDto::RequestCode { phone } => Command::RequestCode { phone },
            CommandDto::SubmitCode { code } => Command::SubmitCode { code },
            CommandDto::SubmitPassword { password } => Command::SubmitPassword { password },
            CommandDto::ListChannels => Command::ListChannels,
            CommandDto::CreateChannel { title } => Command::CreateChannel { title },
            CommandDto::CreateSharedChannel {
                title,
                require_approval,
            } => Command::CreateSharedChannel {
                title,
                require_approval,
            },
            CommandDto::ExportInvite { require_approval } => {
                Command::ExportInvite { require_approval }
            }
            CommandDto::ListJoinRequests => {
                let (reply, _rx) = mpsc::channel();
                Command::ListJoinRequests { reply }
            }
            CommandDto::HideJoinRequest {
                user_id,
                access_hash,
                approve,
            } => {
                let (reply, _rx) = mpsc::channel();
                Command::HideJoinRequest {
                    user_id,
                    access_hash,
                    approve,
                    reply,
                }
            }
            CommandDto::LeaveChannel { id, access_hash } => {
                let (reply, _rx) = mpsc::channel();
                Command::LeaveChannel {
                    id,
                    access_hash,
                    reply,
                }
            }
            CommandDto::EmptyTrash => Command::EmptyTrash,
            CommandDto::OptimizeDrive => Command::OptimizeDrive,
            CommandDto::OptimizeApply => Command::OptimizeApply,
            CommandDto::OpenChannel {
                id,
                access_hash,
                title,
                kind,
            } => Command::OpenChannel {
                id,
                access_hash,
                title,
                kind: kind.into(),
            },
            CommandDto::Sync => Command::Sync,
            CommandDto::LiveSync => Command::LiveSync,
            CommandDto::Upload { path, parent } => Command::Upload {
                path: PathBuf::from(path),
                parent,
            },
            CommandDto::UploadItems {
                items,
                parent,
                wrap,
            } => Command::UploadItems {
                items: items.into_iter().map(PathBuf::from).collect(),
                parent,
                wrap,
            },
            CommandDto::PauseUploadBatch { id } => Command::PauseUploadBatch { id },
            CommandDto::ResumeUploadBatch { id } => Command::ResumeUploadBatch { id },
            CommandDto::CancelUploadBatch { id } => Command::CancelUploadBatch { id },
            CommandDto::RemoveUploadBatch { id } => Command::RemoveUploadBatch { id },
            CommandDto::RetryUploadBatch { id } => Command::RetryUploadBatch { id },
            CommandDto::UploadArchive {
                items,
                name,
                parent,
                password,
            } => Command::UploadArchive {
                items: items.into_iter().map(PathBuf::from).collect(),
                name,
                parent,
                password,
            },
            CommandDto::ImportArchive {
                path,
                parent,
                mode,
                folder_policy,
                file_policy,
            } => Command::ImportArchive {
                path: PathBuf::from(path),
                parent,
                mode: mode.into(),
                folder_policy: folder_policy.into(),
                file_policy: file_policy.into(),
            },
            CommandDto::PlanImport {
                id,
                paths,
                parent,
                extract_archives,
            } => Command::PlanImport {
                id,
                paths: paths.into_iter().map(PathBuf::from).collect(),
                parent,
                extract_archives,
            },
            CommandDto::SetUploadLimit { n } => Command::SetUploadLimit { n },
            CommandDto::ResumeUploads => Command::ResumeUploads,
            CommandDto::Download { file_id, dest } => Command::Download {
                file_id,
                dest: PathBuf::from(dest),
            },
            CommandDto::Mkdir { parent, name } => Command::Mkdir { parent, name },
            CommandDto::MkdirId { id, parent, name } => Command::MkdirId { id, parent, name },
            CommandDto::Rename { obj, name } => Command::Rename { obj, name },
            CommandDto::Move { obj, parent } => Command::Move { obj, parent },
            CommandDto::Copy { obj, parent } => Command::Copy { obj, parent },
            CommandDto::Delete { obj } => Command::Delete { obj },
            CommandDto::Restore { obj } => Command::Restore { obj },
            CommandDto::Purge { obj } => Command::Purge { obj },
            CommandDto::Cancel { id } => Command::Cancel { id },
            CommandDto::Pause { id } => Command::Pause { id },
            CommandDto::Resume { id } => Command::Resume { id },
            CommandDto::Unlock { password } => Command::Unlock { password },
            CommandDto::Lock => Command::Lock,
            CommandDto::EnableEncryption { password, hint } => {
                Command::EnableEncryption { password, hint }
            }
            CommandDto::JoinInvite { link } => Command::JoinInvite { link },
            CommandDto::FetchThumbnail { file_id } => Command::FetchThumbnail { file_id },
            CommandDto::GalleryPage {
                request_id,
                filter,
                cursor,
                limit,
            } => Command::GalleryPage {
                request_id,
                filter,
                cursor,
                limit,
            },
            CommandDto::FetchPreview { file_id } => Command::FetchPreview { file_id },
            CommandDto::Adopt { msg_id, parent } => Command::Adopt { msg_id, parent },
            CommandDto::Stream { obj } => Command::Stream { obj },
            CommandDto::GetPlaybackPosition {
                drive_id,
                object_id,
            } => Command::GetPlaybackPosition {
                drive_id,
                object_id,
            },
            CommandDto::SetPlaybackPosition {
                drive_id,
                object_id,
                position_seconds,
                duration_seconds,
            } => Command::SetPlaybackPosition {
                drive_id,
                object_id,
                position_seconds,
                duration_seconds,
            },
            CommandDto::Mount { dir } => Command::Mount {
                dir: PathBuf::from(dir),
            },
            CommandDto::Unmount => Command::Unmount,
            CommandDto::BackupPhotos { paths } => Command::BackupPhotos {
                paths: paths.into_iter().map(PathBuf::from).collect(),
            },
            CommandDto::BackupAddSource { path, name } => Command::BackupAddSource {
                path: PathBuf::from(path),
                name,
            },
            CommandDto::BackupRemoveSource { source_id } => Command::BackupRemoveSource { source_id },
            CommandDto::BackupConfigure {
                enabled,
                photos,
                videos,
                destination_parent,
            } => Command::BackupConfigure {
                enabled,
                photos,
                videos,
                destination_parent,
            },
            CommandDto::BackupPause => Command::BackupPause,
            CommandDto::BackupResume => Command::BackupResume,
            CommandDto::BackupRetry { key } => Command::BackupRetry { key },
            CommandDto::BackupStatus => Command::BackupStatus,
            CommandDto::WatchBackup { dir } => Command::WatchBackup {
                dir: PathBuf::from(dir),
            },
            CommandDto::AddSyncPair { local, remote } => Command::AddSyncPair {
                local: PathBuf::from(local),
                remote,
            },
            CommandDto::SignOut => Command::SignOut,
            CommandDto::ListAccounts => Command::ListAccounts,
            CommandDto::SwitchAccount { id } => Command::SwitchAccount { id },
            CommandDto::AddAccount => Command::AddAccount,
            CommandDto::RemoveAccount { id } => Command::RemoveAccount { id },
            CommandDto::SourceCandidates => Command::SourceCandidates,
            CommandDto::SourcesList => Command::SourcesList,
            CommandDto::SourceConnect {
                kind,
                id,
                access_hash,
            } => Command::SourceConnect {
                kind,
                id,
                access_hash,
            },
            CommandDto::SourceConnectPublic { input } => Command::SourceConnectPublic { input },
            CommandDto::SourceDisconnect {
                kind,
                id,
                generation,
            } => Command::SourceDisconnect {
                kind,
                id,
                generation,
            },
            CommandDto::SourceGroupSave { group_id, name } => {
                Command::SourceGroupSave { group_id, name }
            }
            CommandDto::SourceGroupDelete { group_id } => Command::SourceGroupDelete { group_id },
            CommandDto::SourceMoveGroup {
                kind,
                id,
                generation,
                group_id,
            } => Command::SourceMoveGroup {
                kind,
                id,
                generation,
                group_id,
            },
            CommandDto::SourceBrowse {
                kind,
                id,
                generation,
                offset_id,
                limit,
                media_kind,
                query,
                topic_id,
            } => Command::SourceBrowse {
                kind,
                id,
                generation,
                offset_id,
                limit,
                media_kind,
                query,
                topic_id,
            },
            CommandDto::SourceTopics {
                kind,
                id,
                generation,
                query,
                offset_date,
                offset_id,
                offset_topic,
                limit,
            } => Command::SourceTopics {
                kind,
                id,
                generation,
                query,
                offset_date,
                offset_id,
                offset_topic,
                limit,
            },
            CommandDto::SourceStream {
                kind,
                id,
                generation,
                msg_id,
            } => Command::SourceStream {
                kind,
                id,
                generation,
                msg_id,
            },
            CommandDto::SourceSave {
                kind,
                id,
                generation,
                msg_id,
                parent,
                identity,
            } => Command::SourceSave {
                kind,
                id,
                generation,
                msg_id,
                parent,
                identity,
            },
            CommandDto::SourceSaveEncrypted {
                kind,
                id,
                generation,
                msg_id,
                parent,
                identity,
            } => Command::SourceSaveEncrypted {
                kind,
                id,
                generation,
                msg_id,
                parent,
                identity,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupSourceDto {
    pub id: String,
    pub kind: String,
    pub root: String,
    pub name: String,
    pub enabled: bool,
    pub scan_complete: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupJobDto {
    pub key: String,
    pub source_id: String,
    pub asset_id: String,
    pub path: String,
    pub name: String,
    pub media_type: String,
    pub rel_dir: String,
    pub size: i64,
    pub status: &'static str,
    pub attempts: u32,
    pub next_attempt_at: i64,
    pub last_error: String,
    pub remote_message_id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupStatusDto {
    pub drive_id: i64,
    pub enabled: bool,
    pub photos: bool,
    pub videos: bool,
    pub manual_paused: bool,
    pub pending: i64,
    pub uploading: i64,
    pub complete: i64,
    pub error: i64,
    pub paused: i64,
    pub missing: i64,
    pub last_error: String,
    pub blocked_reason: Option<String>,
    pub device_name: String,
    pub destination_parent_id: String,
    pub sources: Vec<BackupSourceDto>,
    pub jobs: Vec<BackupJobDto>,
}

impl From<tg::BackupStatusReport> for BackupStatusDto {
    fn from(r: tg::BackupStatusReport) -> Self {
        Self {
            drive_id: r.drive_id,
            enabled: r.enabled,
            photos: r.photos,
            videos: r.videos,
            manual_paused: r.manual_paused,
            pending: r.pending,
            uploading: r.uploading,
            complete: r.complete,
            error: r.error,
            paused: r.paused,
            missing: r.missing,
            last_error: r.last_error,
            blocked_reason: r.blocked_reason,
            device_name: r.device_name,
            destination_parent_id: r.destination_parent_id,
            sources: r
                .sources
                .into_iter()
                .map(|s| BackupSourceDto {
                    id: s.id,
                    kind: s.kind,
                    root: s.root.to_string_lossy().into_owned(),
                    name: s.name,
                    enabled: s.enabled,
                    scan_complete: s.scan_complete,
                })
                .collect(),
            jobs: r
                .jobs
                .into_iter()
                .map(|j| BackupJobDto {
                    key: j.key,
                    source_id: j.source_id,
                    asset_id: j.asset_id,
                    path: j.path.to_string_lossy().into_owned(),
                    name: j.name,
                    media_type: j.media_type,
                    rel_dir: j.rel_dir,
                    size: j.size,
                    status: j.status.as_str(),
                    attempts: j.attempts,
                    next_attempt_at: j.next_attempt_at,
                    last_error: j.last_error,
                    remote_message_id: j.remote_message_id,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ImportFailureDto {
    pub path: String,
    pub message: String,
    pub code: String,
    pub retryable: bool,
}

impl From<ImportFailure> for ImportFailureDto {
    fn from(f: ImportFailure) -> Self {
        Self {
            path: f.path,
            message: f.message,
            code: f.code,
            retryable: f.retryable,
        }
    }
}

fn import_phase_name(phase: ImportPhase) -> &'static str {
    match phase {
        ImportPhase::Scanning => "scanning",
        ImportPhase::Extracting => "extracting",
        ImportPhase::CreatingFolders => "creating_folders",
        ImportPhase::Uploading => "uploading",
        ImportPhase::Completed => "completed",
        ImportPhase::Failed => "failed",
    }
}

fn import_status_name(status: ImportCompletionStatus) -> &'static str {
    match status {
        ImportCompletionStatus::Done => "done",
        ImportCompletionStatus::Failed => "failed",
        ImportCompletionStatus::Canceled => "canceled",
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "event")]
pub enum EventDto {
    Connected {
        authorized: bool,
    },
    CodeSent,
    NeedPassword {
        hint: String,
    },
    SignedIn {
        name: String,
    },
    Channels {
        channels: Vec<ChannelDto>,
    },
    ChannelOpened {
        info: ChannelDto,
        pending_uploads: usize,
    },
    Namespace {
        folders: Vec<FolderDto>,
        files: Vec<FileDto>,
        trash: Vec<TrashDto>,
        unadopted: Vec<UnadoptedDto>,
        has_vault: bool,
    },
    Transfer {
        id: String,
        label: String,
        sent: i64,
        total: i64,
        state: &'static str,
    },
    ImportProgress {
        id: String,
        phase: &'static str,
        total_files: usize,
        completed_files: usize,
        failed_files: usize,
        skipped_files: usize,
        total_bytes: i64,
        completed_bytes: i64,
        active_file: Option<String>,
    },
    ImportFinished {
        id: String,
        status: &'static str,
        files_uploaded: usize,
        files_failed: usize,
        files_skipped: usize,
        files_unattempted: usize,
        folders_created: usize,
        folders_merged: usize,
        conflicts_skipped: usize,
        oversize: usize,
        empty: usize,
        ignored: usize,
        bytes_uploaded: i64,
        total_bytes: i64,
        error_count: usize,
        errors: Vec<String>,
        failures: Vec<ImportFailureDto>,
    },
    ImportPlan {
        id: String,
        plan: ImportPlan,
    },
    UploadBatch {
        batch: UploadBatchDto,
    },
    Error {
        context: &'static str,
        message: String,
    },
    VaultState {
        configured: bool,
        unlocked: bool,
        hint: String,
    },
    InviteLink {
        link: String,
    },
    JoinRequested {
        hash: String,
    },
    JoinRequests {
        requests: Vec<JoinRequestInfoDto>,
    },
    ShareActionResult {
        action: String,
        success: bool,
        message: String,
    },
    GalleryPage {
        request_id: String,
        page: tdrive::project::MediaPage,
    },
    ThumbnailReady {
        file_id: String,
        path: String,
    },
    ThumbnailFailed {
        file_id: String,
    },
    PreviewReady {
        file_id: String,
        path: String,
    },
    PreviewFailed {
        file_id: String,
    },
    SyncState {
        active: bool,
    },
    Status {
        message: String,
    },
    OptimizePlan {
        dead: usize,
        scanned: usize,
    },
    StreamUrl {
        url: String,
        hls_url: Option<String>,
        preview_url: Option<String>,
        mime_type: String,
        ffmpeg_available: bool,
    },
    PlaybackPosition {
        drive_id: i64,
        object_id: String,
        position: Option<PlaybackPosition>,
    },
    SourceCandidates {
        candidates: Vec<SourceCandidate>,
    },
    SourcesList {
        sources: Vec<SourceConnection>,
        organization: SourceOrganization,
    },
    SourceConnected {
        connection: SourceConnection,
    },
    SourceDisconnected {
        peer_kind: SourcePeerKind,
        peer_id: i64,
        generation: String,
    },
    SourceOrganization {
        organization: SourceOrganization,
    },
    SourceMediaPage {
        page: SourceMediaPage,
    },
    SourceTopicPage {
        page: SourceTopicPage,
    },
    SourceStreamUrl {
        url: String,
        msg_id: i64,
    },
    SourceSaveDone {
        file_id: String,
        path: String,
    },
    DavUrl {
        url: String,
    },
    MountState {
        dir: Option<String>,
        error: Option<String>,
    },
    Accounts {
        accounts: Vec<AccountDto>,
        active: Option<String>,
    },
    BackupStatus {
        report: BackupStatusDto,
    },
    SignedOut,
}

impl From<Event> for EventDto {
    fn from(ev: Event) -> Self {
        match ev {
            Event::Connected { authorized } => Self::Connected { authorized },
            Event::CodeSent => Self::CodeSent,
            Event::NeedPassword { hint } => Self::NeedPassword { hint },
            Event::SignedIn { name } => Self::SignedIn { name },
            Event::Channels(channels) => Self::Channels {
                channels: channels.into_iter().map(ChannelDto::from).collect(),
            },
            Event::ChannelOpened {
                info,
                pending_uploads,
            } => Self::ChannelOpened {
                info: info.into(),
                pending_uploads,
            },
            Event::Namespace(ns) => {
                let mut folders: Vec<FolderDto> =
                    ns.folders.values().map(FolderDto::from).collect();
                folders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                let mut files: Vec<FileDto> = ns
                    .files
                    .values()
                    .map(|f| FileDto::from_entry(f, &ns))
                    .collect();
                files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                let mut trash: Vec<TrashDto> = ns.trash.values().map(TrashDto::from).collect();
                trash.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at));
                let unadopted: Vec<UnadoptedDto> =
                    ns.unadopted.iter().map(UnadoptedDto::from).collect();
                Self::Namespace {
                    folders,
                    files,
                    trash,
                    unadopted,
                    has_vault: ns.encfg.is_some(),
                }
            }
            Event::Transfer(t) => Self::Transfer {
                id: t.id,
                label: t.label,
                sent: t.sent,
                total: t.total,
                state: match t.state {
                    TransferState::Active => "active",
                    TransferState::Paused => "paused",
                    TransferState::Done => "done",
                    TransferState::Failed => "failed",
                },
            },
            Event::ImportProgress(u) => Self::ImportProgress {
                id: u.id,
                phase: import_phase_name(u.phase),
                total_files: u.total_files,
                completed_files: u.completed_files,
                failed_files: u.failed_files,
                skipped_files: u.skipped_files,
                total_bytes: u.total_bytes,
                completed_bytes: u.completed_bytes,
                active_file: u.active_file,
            },
            Event::ImportFinished(s) => Self::ImportFinished {
                id: s.id,
                status: import_status_name(s.status),
                files_uploaded: s.files_uploaded,
                files_failed: s.files_failed,
                files_skipped: s.files_skipped,
                files_unattempted: s.files_unattempted,
                folders_created: s.folders_created,
                folders_merged: s.folders_merged,
                conflicts_skipped: s.conflicts_skipped,
                oversize: s.oversize,
                empty: s.empty,
                ignored: s.ignored,
                bytes_uploaded: s.bytes_uploaded,
                total_bytes: s.total_bytes,
                error_count: s.error_count,
                errors: s.errors,
                failures: s.failures.into_iter().map(ImportFailureDto::from).collect(),
            },
            Event::ImportPlan { id, plan } => Self::ImportPlan { id, plan },
            Event::UploadBatch(b) => Self::UploadBatch {
                batch: UploadBatchDto {
                    id: b.id,
                    state: batch_state_str(b.state),
                    total_files: b.total_files,
                    completed_files: b.completed_files,
                    failed_files: b.failed_files,
                    cancelled_files: b.cancelled_files,
                    total_bytes: b.total_bytes,
                    sent_bytes: b.sent_bytes,
                    bytes_per_sec: b.bytes_per_sec,
                    files: b.files.into_iter().map(UploadBatchFileDto::from).collect(),
                },
            },
            Event::Error { context, message } => Self::Error { context, message },
            Event::VaultState {
                configured,
                unlocked,
                hint,
            } => Self::VaultState {
                configured,
                unlocked,
                hint,
            },
            Event::InviteLink { link } => Self::InviteLink { link },
            Event::JoinRequested { hash } => Self::JoinRequested { hash },
            Event::JoinRequests(requests) => Self::JoinRequests {
                requests: requests.into_iter().map(JoinRequestInfoDto::from).collect(),
            },
            Event::ShareActionResult {
                action,
                success,
                message,
            } => Self::ShareActionResult {
                action,
                success,
                message,
            },
            Event::GalleryPage { request_id, page } => Self::GalleryPage { request_id, page },
            Event::ThumbnailReady { file_id, path } => Self::ThumbnailReady {
                file_id,
                path: path.to_string_lossy().into_owned(),
            },
            Event::ThumbnailFailed { file_id } => Self::ThumbnailFailed { file_id },
            Event::PreviewReady { file_id, path } => Self::PreviewReady {
                file_id,
                path: path.to_string_lossy().into_owned(),
            },
            Event::PreviewFailed { file_id } => Self::PreviewFailed { file_id },
            Event::SyncState { active } => Self::SyncState { active },
            Event::Status { message } => Self::Status { message },
            Event::OptimizePlan { dead, scanned } => Self::OptimizePlan { dead, scanned },
            Event::StreamUrl {
                url,
                hls_url,
                preview_url,
                mime_type,
                ffmpeg_available,
            } => Self::StreamUrl {
                url,
                hls_url,
                preview_url,
                mime_type,
                ffmpeg_available,
            },
            Event::PlaybackPosition {
                drive_id,
                object_id,
                position,
            } => Self::PlaybackPosition {
                drive_id,
                object_id,
                position,
            },
            Event::SourceCandidates(candidates) => Self::SourceCandidates { candidates },
            Event::SourcesList {
                sources,
                organization,
            } => Self::SourcesList {
                sources,
                organization,
            },
            Event::SourceConnected(connection) => Self::SourceConnected { connection },
            Event::SourceDisconnected {
                peer_kind,
                peer_id,
                generation,
            } => Self::SourceDisconnected {
                peer_kind,
                peer_id,
                generation,
            },
            Event::SourceOrganization(organization) => Self::SourceOrganization { organization },
            Event::SourceMediaPage(page) => Self::SourceMediaPage { page },
            Event::SourceTopicPage(page) => Self::SourceTopicPage { page },
            Event::SourceStreamUrl { url, msg_id } => Self::SourceStreamUrl { url, msg_id },
            Event::SourceSaveDone { file_id, path } => Self::SourceSaveDone { file_id, path },
            Event::DavUrl { url } => Self::DavUrl { url },
            Event::MountState { dir, error } => Self::MountState {
                dir: dir.map(|p| p.to_string_lossy().into_owned()),
                error,
            },
            Event::Accounts { accounts, active } => Self::Accounts {
                accounts: accounts
                    .into_iter()
                    .map(|a| AccountDto {
                        id: a.id,
                        label: a.label,
                        drives: a.drives,
                    })
                    .collect(),
                active,
            },
            Event::BackupStatus(report) => Self::BackupStatus {
                report: report.into(),
            },
            Event::SignedOut => Self::SignedOut,
        }
    }
}

unsafe fn c_str_arg<'a>(ptr: *const c_char, name: &str) -> Result<&'a str, String> {
    if ptr.is_null() {
        return Err(format!("null {name}"));
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|e| format!("invalid UTF-8 in {name}: {e}"))
}

/// Verifies a signed update manifest, persists any authenticated key rotation, and
/// selects an artifact using a JSON array of preferred kind strings.
///
/// # Safety
/// All pointer arguments must be valid null-terminated UTF-8 C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_update_verify_manifest(
    manifest_json: *const c_char,
    current_version: *const c_char,
    preferred_kinds_json: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<serde_json::Value, String> {
        let manifest_bytes = unsafe { c_str_arg(manifest_json, "manifest json") }?.as_bytes().to_vec();
        let current = unsafe { c_str_arg(current_version, "current version") }?;
        let preferred_raw = unsafe { c_str_arg(preferred_kinds_json, "preferred artifact kinds") }?;
        let preferred: Vec<String> = if preferred_raw.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(preferred_raw)
                .map_err(|e| format!("invalid preferred artifact kind JSON: {e}"))?
        };
        let preferred_refs: Vec<&str> = preferred.iter().map(String::as_str).collect();

        let update_root = default_update_root().map_err(|e| e.to_string())?;
        let trust_path = trust_store_path(&update_root);
        let trust = load_trust_store(&trust_path).map_err(|e| e.to_string())?;
        let verified = verify_manifest_json(&manifest_bytes, &trust).map_err(|e| e.to_string())?;
        if verified.updated_trust != trust {
            save_trust_store(&trust_path, &verified.updated_trust).map_err(|e| e.to_string())?;
        }
        if !tdrive::updater::is_newer(&verified.manifest.version, current) {
            return Ok(serde_json::json!({
                "ok": true,
                "update": serde_json::Value::Null,
                "trust_transition": format!("{:?}", verified.transition),
            }));
        }
        let artifact = select_artifact(
            &verified.manifest,
            "windows-x86_64",
            &preferred_refs,
        )
        .cloned();
        Ok(serde_json::json!({
            "ok": true,
            "trust_transition": format!("{:?}", verified.transition),
            "update": {
                "version": verified.manifest.version,
                "tag": verified.manifest.tag,
                "mandatory": verified.manifest.mandatory,
                "min_version": verified.manifest.min_version,
                "changelog_url": verified.manifest.changelog_url,
                "artifact": artifact,
            },
        }))
    })();
    match result {
        Ok(value) => into_c_string(value.to_string()),
        Err(e) => err_json(e),
    }
}

/// Verifies a downloaded artifact's exact size and SHA-256 digest.
///
/// # Safety
/// `path` and `expected_sha256` must be valid null-terminated UTF-8 C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_update_verify_artifact(
    path: *const c_char,
    expected_sha256: *const c_char,
    expected_size: u64,
) -> *mut c_char {
    let result = (|| -> Result<(), String> {
        let path = PathBuf::from(unsafe { c_str_arg(path, "artifact path") }?);
        let sha = unsafe { c_str_arg(expected_sha256, "expected sha256") }?;
        verify_file_digest(&path, expected_size, sha).map_err(|e| e.to_string())
    })();
    match result {
        Ok(()) => ok_json(),
        Err(e) => err_json(e),
    }
}

/// Copies the current install payload into the rollback staging area and starts a
/// pending first-run handshake transaction.
///
/// # Safety
/// All pointer arguments must be valid null-terminated UTF-8 C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_update_begin_rollback(
    install_dir: *const c_char,
    current_version: *const c_char,
    new_version: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<serde_json::Value, String> {
        let install = PathBuf::from(unsafe { c_str_arg(install_dir, "install dir") }?);
        let current = unsafe { c_str_arg(current_version, "current version") }?;
        let new = unsafe { c_str_arg(new_version, "new version") }?;
        let root = default_update_root().map_err(|e| e.to_string())?;
        let state = begin_update(&root, &install, current, new).map_err(|e| e.to_string())?;
        serde_json::to_value(state).map_err(|e| e.to_string())
    })();
    match result {
        Ok(state) => into_c_string(serde_json::json!({ "ok": true, "state": state }).to_string()),
        Err(e) => err_json(e),
    }
}

/// Evaluates the rollback first-run handshake for the running version.
///
/// # Safety
/// `current_version` must be a valid null-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_update_startup_handshake(
    current_version: *const c_char,
) -> *mut c_char {
    let result = (|| -> Result<serde_json::Value, String> {
        let current = unsafe { c_str_arg(current_version, "current version") }?;
        let root = default_update_root().map_err(|e| e.to_string())?;
        let assessment = evaluate_startup(&root, current).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "ok": true,
            "action": format!("{:?}", assessment.action),
            "attempt": assessment.attempt,
            "reason": assessment.reason,
        }))
    })();
    match result {
        Ok(value) => into_c_string(value.to_string()),
        Err(e) => err_json(e),
    }
}

/// Marks the running update healthy after the WinUI shell has survived startup.
///
/// # Safety
/// `current_version` must be a valid null-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_update_mark_success(current_version: *const c_char) -> *mut c_char {
    let result = (|| -> Result<bool, String> {
        let current = unsafe { c_str_arg(current_version, "current version") }?;
        let root = default_update_root().map_err(|e| e.to_string())?;
        mark_startup_success(&root, current).map_err(|e| e.to_string())
    })();
    match result {
        Ok(marked) => into_c_string(serde_json::json!({ "ok": true, "marked": marked }).to_string()),
        Err(e) => err_json(e),
    }
}

/// Launches the detached rollback script. The host process must exit immediately
/// after receiving `ok` from this function.
#[unsafe(no_mangle)]
pub extern "C" fn tdrive_core_update_launch_rollback(pid: u32) -> *mut c_char {
    let result = default_update_root()
        .map_err(|e| e.to_string())
        .and_then(|root| launch_rollback(&root, pid).map_err(|e| e.to_string()));
    match result {
        Ok(script) => into_c_string(
            serde_json::json!({ "ok": true, "script": script.to_string_lossy() }).to_string(),
        ),
        Err(e) => err_json(e),
    }
}

/// Returns the static null-terminated version string of `tdrive_core`.
#[unsafe(no_mangle)]
pub extern "C" fn tdrive_core_version() -> *const c_char {
    VERSION_CSTR
        .get_or_init(|| CString::new(env!("CARGO_PKG_VERSION")).unwrap())
        .as_ptr()
}

/// Loads `AppConfig` as `{"ok":true,"config":{...}|null}`. Caller frees with `tdrive_core_free_string`.
#[unsafe(no_mangle)]
pub extern "C" fn tdrive_core_load_config() -> *mut c_char {
    match AppConfig::load() {
        Ok(cfg) => into_c_string(serde_json::json!({ "ok": true, "config": cfg }).to_string()),
        Err(e) => err_json(e),
    }
}

/// Saves `AppConfig` JSON atomically. Caller frees the returned status JSON with `tdrive_core_free_string`.
///
/// # Safety
/// `json` must be a valid null-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_save_config(json: *const c_char) -> *mut c_char {
    if json.is_null() {
        return err_json("null config json");
    }
    let text = match unsafe { CStr::from_ptr(json) }.to_str() {
        Ok(s) => s,
        Err(e) => return err_json(e),
    };
    let cfg: AppConfig = match serde_json::from_str(text) {
        Ok(c) => c,
        Err(e) => return err_json(e),
    };
    match cfg.save() {
        Ok(()) => ok_json(),
        Err(e) => err_json(e),
    }
}

/// Acquires the single-instance lock and spawns the Telegram worker thread. Idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn tdrive_core_spawn() -> *mut c_char {
    if RUNTIME.get().is_some() {
        return ok_json();
    }
    let lock = match config::instance_lock() {
        Ok(l) => l,
        Err(e) => return err_json(e),
    };
    let handle = tg::spawn();
    let (std_tx, std_rx) = mpsc::channel::<Event>();
    let event_tx = std_tx.clone();
    let async_rx = handle.rx;
    std::thread::spawn(move || {
        while let Ok(ev) = async_rx.recv_blocking() {
            if std_tx.send(ev).is_err() {
                break;
            }
        }
    });
    let _ = RUNTIME.set(CoreRuntime {
        tx: handle.tx,
        rx: Mutex::new(std_rx),
        event_tx,
        _lock: Mutex::new(Some(lock)),
    });
    ok_json()
}

/// Dispatches a JSON-encoded command to the worker. Caller frees the returned JSON string.
///
/// # Safety
/// `json` must be a valid null-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_dispatch(json: *const c_char) -> *mut c_char {
    let Some(rt) = RUNTIME.get() else {
        return err_json("worker not running");
    };
    if json.is_null() {
        return err_json("null command json");
    }
    let text = match unsafe { CStr::from_ptr(json) }.to_str() {
        Ok(s) => s,
        Err(e) => return err_json(e),
    };
    let dto: CommandDto = match serde_json::from_str(text) {
        Ok(c) => c,
        Err(e) => return err_json(format!("invalid command: {e}")),
    };

    if matches!(dto, CommandDto::ListJoinRequests) {
        let (reply, rx) = mpsc::channel();
        if rt.tx.send(Command::ListJoinRequests { reply }).is_err() {
            return err_json("worker channel closed");
        }
        let events = rt.event_tx.clone();
        std::thread::spawn(move || {
            let ev = match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Ok(requests)) => Event::JoinRequests(requests),
                Ok(Err(message)) => Event::ShareActionResult {
                    action: "list_join_requests".to_string(),
                    success: false,
                    message,
                },
                Err(_) => Event::ShareActionResult {
                    action: "list_join_requests".to_string(),
                    success: false,
                    message: "timed out waiting for join requests".to_string(),
                },
            };
            let _ = events.send(ev);
        });
        return ok_json();
    }

    if let CommandDto::HideJoinRequest {
        user_id,
        access_hash,
        approve,
    } = dto
    {
        let (reply, rx) = mpsc::channel();
        if rt
            .tx
            .send(Command::HideJoinRequest {
                user_id,
                access_hash,
                approve,
                reply,
            })
            .is_err()
        {
            return err_json("worker channel closed");
        }
        let events = rt.event_tx.clone();
        std::thread::spawn(move || {
            let action = if approve {
                "approve_join_request"
            } else {
                "deny_join_request"
            }
            .to_string();
            let ev = match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Ok(())) => Event::ShareActionResult {
                    action: action.clone(),
                    success: true,
                    message: if approve {
                        "Join request approved".to_string()
                    } else {
                        "Join request denied".to_string()
                    },
                },
                Ok(Err(message)) => Event::ShareActionResult {
                    action,
                    success: false,
                    message,
                },
                Err(_) => Event::ShareActionResult {
                    action,
                    success: false,
                    message: "timed out waiting for Telegram".to_string(),
                },
            };
            let _ = events.send(ev);
        });
        return ok_json();
    }

    if let CommandDto::LeaveChannel { id, access_hash } = dto {
        let (reply, rx) = mpsc::channel();
        if rt
            .tx
            .send(Command::LeaveChannel {
                id,
                access_hash,
                reply,
            })
            .is_err()
        {
            return err_json("worker channel closed");
        }
        let events = rt.event_tx.clone();
        std::thread::spawn(move || {
            let ev = match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(Ok(())) => Event::ShareActionResult {
                    action: "leave_drive".to_string(),
                    success: true,
                    message: "Left shared drive".to_string(),
                },
                Ok(Err(message)) => Event::ShareActionResult {
                    action: "leave_drive".to_string(),
                    success: false,
                    message,
                },
                Err(_) => Event::ShareActionResult {
                    action: "leave_drive".to_string(),
                    success: false,
                    message: "timed out waiting for Telegram".to_string(),
                },
            };
            let _ = events.send(ev);
        });
        return ok_json();
    }

    match rt.tx.send(dto.into()) {
        Ok(()) => ok_json(),
        Err(_) => err_json("worker channel closed"),
    }
}

/// Waits up to `timeout_ms` for the next event and returns it as JSON, or `null` on timeout.
/// Caller frees non-null pointers with `tdrive_core_free_string`.
#[unsafe(no_mangle)]
pub extern "C" fn tdrive_core_poll(timeout_ms: c_int) -> *mut c_char {
    let Some(rt) = RUNTIME.get() else {
        return std::ptr::null_mut();
    };
    let rx = match rt.rx.lock() {
        Ok(g) => g,
        Err(_) => return std::ptr::null_mut(),
    };
    let ev = if timeout_ms <= 0 {
        rx.try_recv().ok()
    } else {
        rx.recv_timeout(Duration::from_millis(timeout_ms as u64))
            .ok()
    };
    match ev {
        Some(e) => {
            let dto = EventDto::from(e);
            match serde_json::to_string(&dto) {
                Ok(s) => into_c_string(s),
                Err(err) => err_json(err),
            }
        }
        None => std::ptr::null_mut(),
    }
}

/// Releases the instance lock on clean application shutdown.
#[unsafe(no_mangle)]
pub extern "C" fn tdrive_core_shutdown() {
    #[cfg(windows)]
    {
        let _ = tdrive::mountos::cleanup_recorded_mount();
    }
    if let Some(rt) = RUNTIME.get() {
        if let Ok(mut guard) = rt._lock.lock() {
            guard.take();
        }
    }
}

/// Frees a heap-allocated C string previously returned by `tdrive_core_*`.
///
/// # Safety
/// `ptr` must be null or a pointer returned by a `tdrive_core_*` function in this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdrive_core_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_dto_deserializes_core_actions() {
        let cases = [
            r#"{"cmd":"Connect","api_id":12345,"api_hash":"abcdef"}"#,
            r#"{"cmd":"RequestCode","phone":"+15551234567"}"#,
            r#"{"cmd":"SubmitCode","code":"12345"}"#,
            r#"{"cmd":"SubmitPassword","password":"secret"}"#,
            r#"{"cmd":"ListChannels"}"#,
            r#"{"cmd":"ExportInvite","require_approval":true}"#,
            r#"{"cmd":"ListJoinRequests"}"#,
            r#"{"cmd":"HideJoinRequest","user_id":42,"access_hash":99,"approve":true}"#,
            r#"{"cmd":"LeaveChannel","id":42,"access_hash":99}"#,
            r#"{"cmd":"OpenChannel","id":42,"access_hash":99,"title":"Drive","kind":"broadcast"}"#,
            r#"{"cmd":"Mkdir","parent":"","name":"Docs"}"#,
            r#"{"cmd":"UploadItems","items":["C:\\a.txt"],"parent":"","wrap":null}"#,
            r#"{"cmd":"ImportArchive","path":"C:\\photos.zip","parent":"","mode":"extract","folder_policy":"merge","file_policy":"skip"}"#,
            r#"{"cmd":"PlanImport","id":"plan-1","paths":["C:\\photos.zip"],"parent":"","extract_archives":true}"#,
            r#"{"cmd":"PauseUploadBatch","id":"batch-1"}"#,
            r#"{"cmd":"ResumeUploadBatch","id":"batch-1"}"#,
            r#"{"cmd":"CancelUploadBatch","id":"batch-1"}"#,
            r#"{"cmd":"RemoveUploadBatch","id":"batch-1"}"#,
            r#"{"cmd":"RetryUploadBatch","id":"batch-1"}"#,
            r#"{"cmd":"EnableEncryption","password":"pw","hint":"h"}"#,
            r#"{"cmd":"GalleryPage","request_id":"gallery-1","filter":"all","cursor":null,"limit":128}"#,
            r#"{"cmd":"GetPlaybackPosition","drive_id":7,"object_id":"f:10"}"#,
            r#"{"cmd":"SetPlaybackPosition","drive_id":7,"object_id":"f:10","position_seconds":12.5,"duration_seconds":100.0}"#,
            r#"{"cmd":"ListAccounts"}"#,
            r#"{"cmd":"Mount","dir":"T:"}"#,
            r#"{"cmd":"Unmount"}"#,
            r#"{"cmd":"SourceCandidates"}"#,
            r#"{"cmd":"SourceConnectPublic","input":"@publicname"}"#,
            r#"{"cmd":"SourceBrowse","kind":"channel","id":42,"generation":"g","limit":20,"media_kind":"videos","query":"x","topic_id":0}"#,
            r#"{"cmd":"SourceTopics","kind":"supergroup","id":42,"generation":"g","limit":20}"#,
            r#"{"cmd":"SourceStream","kind":"channel","id":42,"generation":"g","msg_id":7}"#,
            r#"{"cmd":"SourceSave","kind":"channel","id":42,"generation":"g","msg_id":7,"parent":"","identity":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#,
            r#"{"cmd":"SourceSaveEncrypted","kind":"channel","id":42,"generation":"g","msg_id":7,"parent":"","identity":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#,
            r#"{"cmd":"BackupAddSource","path":"C:\\Photos","name":"Camera roll"}"#,
            r#"{"cmd":"BackupRemoveSource","source_id":"folder-abc"}"#,
            r#"{"cmd":"BackupConfigure","enabled":true,"photos":true,"videos":false,"destination_parent":""}"#,
            r#"{"cmd":"BackupPause"}"#,
            r#"{"cmd":"BackupResume"}"#,
            r#"{"cmd":"BackupRetry","key":null}"#,
            r#"{"cmd":"BackupStatus"}"#,
        ];
        for raw in cases {
            let dto: CommandDto = serde_json::from_str(raw).expect(raw);
            let _cmd: Command = dto.into();
        }
    }

    #[test]
    fn share_events_serialize_join_requests_and_action_results() {
        let requests = EventDto::from(Event::JoinRequests(vec![tg::JoinRequestInfo {
            user_id: 42,
            access_hash: 99,
            display_name: "Ada Lovelace".into(),
            username: "ada".into(),
            requested_at: 123,
            about: "team access".into(),
        }]));
        let value = serde_json::to_value(requests).unwrap();
        assert_eq!(value["event"], "JoinRequests");
        assert_eq!(value["requests"][0]["display_name"], "Ada Lovelace");

        let result = EventDto::from(Event::ShareActionResult {
            action: "approve_join_request".into(),
            success: true,
            message: "approved".into(),
        });
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(value["event"], "ShareActionResult");
        assert_eq!(value["success"], true);
    }

    #[test]
    fn mount_commands_convert_to_core_commands() {
        let mount: Command = serde_json::from_str::<CommandDto>(r#"{"cmd":"Mount","dir":"T:"}"#)
            .unwrap()
            .into();
        match mount {
            Command::Mount { dir } => assert_eq!(dir, PathBuf::from("T:")),
            _ => panic!("expected Mount"),
        }
        let unmount: Command = serde_json::from_str::<CommandDto>(r#"{"cmd":"Unmount"}"#)
            .unwrap()
            .into();
        assert!(matches!(unmount, Command::Unmount));
    }

    #[test]
    fn mount_state_error_round_trips_to_dto() {
        let ev = EventDto::from(Event::MountState {
            dir: None,
            error: Some("net use failed".into()),
        });
        let value = serde_json::to_value(ev).unwrap();
        assert_eq!(value["event"], "MountState");
        assert_eq!(value["error"], "net use failed");
    }

    #[test]
    fn event_dto_serializes_with_event_tag() {
        let ev = EventDto::from(Event::ChannelOpened {
            info: ChannelInfo {
                id: 7,
                access_hash: 8,
                title: "My Drive".into(),
                kind: DriveKind::Personal,
            },
            pending_uploads: 2,
        });
        let v: serde_json::Value = serde_json::to_value(ev).unwrap();
        assert_eq!(v["event"], "ChannelOpened");
        assert_eq!(v["info"]["kind"], "broadcast");
        assert_eq!(v["info"]["is_personal"], true);
        assert_eq!(v["pending_uploads"], 2);
    }

    #[test]
    fn stream_and_playback_events_serialize_metadata() {
        let stream = EventDto::from(Event::StreamUrl {
            url: "http://127.0.0.1:1/stream/tok/a.mkv".into(),
            hls_url: Some("http://127.0.0.1:1/hls/tok/master.m3u8".into()),
            preview_url: Some("http://127.0.0.1:1/preview/tok".into()),
            mime_type: "video/x-matroska".into(),
            ffmpeg_available: true,
        });
        let v = serde_json::to_value(stream).unwrap();
        assert_eq!(v["event"], "StreamUrl");
        assert_eq!(v["mime_type"], "video/x-matroska");
        assert!(v["hls_url"].is_string());

        let pos = EventDto::from(Event::PlaybackPosition {
            drive_id: 7,
            object_id: "f:10".into(),
            position: Some(PlaybackPosition {
                drive_id: 7,
                object_id: "f:10".into(),
                position_seconds: 12.5,
                duration_seconds: 100.0,
                updated_at: 99,
            }),
        });
        let v = serde_json::to_value(pos).unwrap();
        assert_eq!(v["event"], "PlaybackPosition");
        assert_eq!(v["position"]["position_seconds"], 12.5);
    }

    #[test]
    fn import_event_dto_serializes_aggregate_progress() {
        let ev = EventDto::from(Event::ImportProgress(
            tdrive::archive::ImportProgressUpdate {
                id: "import-1".into(),
                phase: ImportPhase::Uploading,
                total_files: 4,
                completed_files: 2,
                failed_files: 1,
                skipped_files: 0,
                total_bytes: 100,
                completed_bytes: 40,
                active_file: Some("Photos/a.jpg".into()),
            },
        ));
        let v: serde_json::Value = serde_json::to_value(ev).unwrap();
        assert_eq!(v["event"], "ImportProgress");
        assert_eq!(v["phase"], "uploading");
        assert_eq!(v["total_files"], 4);
        assert_eq!(v["completed_bytes"], 40);
        assert_eq!(v["active_file"], "Photos/a.jpg");
    }

    #[test]
    fn upload_batch_event_serializes_progress_state() {
        let ev = EventDto::from(Event::UploadBatch(tg::UploadBatchUpdate {
            id: "batch-1".into(),
            state: UploadBatchState::Active,
            total_files: 2,
            completed_files: 1,
            failed_files: 0,
            cancelled_files: 0,
            total_bytes: 200,
            sent_bytes: 150,
            bytes_per_sec: 50,
            files: vec![UploadBatchFile {
                key: "file-key".into(),
                path: PathBuf::from("C:\\a.txt"),
                parent: String::new(),
                name: "a.txt".into(),
                state: UploadFileState::Done,
                bytes_total: 100,
                bytes_sent: 100,
                error: None,
            }],
        }));
        let v: serde_json::Value = serde_json::to_value(ev).unwrap();
        assert_eq!(v["event"], "UploadBatch");
        assert_eq!(v["batch"]["state"], "active");
        assert_eq!(v["batch"]["completed_files"], 1);
        assert_eq!(v["batch"]["bytes_per_sec"], 50);
        assert_eq!(v["batch"]["files"][0]["state"], "done");
    }

    #[test]
    fn backup_status_event_dto_exposes_jobs_and_sources() {
        let ev = EventDto::from(Event::BackupStatus(tg::BackupStatusReport {
            drive_id: 7,
            enabled: true,
            photos: true,
            videos: true,
            manual_paused: false,
            pending: 1,
            uploading: 0,
            complete: 2,
            error: 0,
            paused: 0,
            missing: 0,
            last_error: String::new(),
            blocked_reason: None,
            device_name: "Desktop-1234abcd".into(),
            destination_parent_id: String::new(),
            sources: vec![tg::BackupSourceInfo {
                id: "folder-a".into(),
                kind: "folder".into(),
                root: PathBuf::from("C:\\Photos"),
                name: "Photos".into(),
                enabled: true,
                scan_complete: true,
            }],
            jobs: vec![tg::BackupJobInfo {
                key: "job-key".into(),
                source_id: "folder-a".into(),
                asset_id: "one.jpg".into(),
                path: PathBuf::from("C:\\Photos\\one.jpg"),
                name: "one.jpg".into(),
                media_type: "photo".into(),
                rel_dir: String::new(),
                size: 12,
                status: tdrive::backup_ledger::BackupJobStatus::Pending,
                attempts: 0,
                next_attempt_at: 0,
                last_error: String::new(),
                remote_message_id: 0,
            }],
        }));
        let v: serde_json::Value = serde_json::to_value(ev).unwrap();
        assert_eq!(v["event"], "BackupStatus");
        assert_eq!(v["report"]["sources"][0]["root"], "C:\\Photos");
        assert_eq!(v["report"]["jobs"][0]["status"], "pending");
    }

    #[test]
    fn version_ffi_returns_non_empty_utf8() {
        let ptr = tdrive_core_version();
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap();
        assert!(!s.is_empty());
    }
}
