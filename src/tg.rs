//! Telegram worker — owns the grammers client on a dedicated tokio runtime
//! thread and translates UI commands into MTProto calls.

use crate::archive::{
    ArchiveImportMode, FileCollisionPolicy, FolderCollisionPolicy, ImportExecutionSummary,
    ImportPlan, ImportProgressUpdate,
};
use crate::backup_ledger::{BackupAsset, BackupJob, BackupJobStatus, BackupLedger};
use crate::config;
use crate::crypto::{self, VaultConfig};
use crate::dav;
#[cfg(target_os = "linux")]
use crate::fusefs;
use crate::journal::{
    DownloadJob, Journal, PartReceipt, TelegramUploadSession, UploadChunkReceipt, UploadJob,
};
use crate::ops::{self, VfsOp};
use crate::project::{MediaFilter, MediaPage, Namespace};
use crate::remote::Remote;
use crate::sources as srcs;
use crate::stream;
use crate::upload_queue::{
    UploadBatch, UploadBatchFile, UploadBatchState, UploadFileState, UploadQueue,
};
use crate::wire::{self, Op};
use anyhow::{Context, Result, anyhow};
use futures_util::FutureExt;
use grammers_client::client::{LoginToken, PasswordToken};
use grammers_client::media::Media;
use grammers_client::message::InputMessage;
use grammers_client::peer::Peer;
use grammers_client::session::storages::SqliteSession;
use grammers_client::session::types::{ChannelKind, PeerAuth, PeerId, PeerRef};
use grammers_client::{Client, SignInError, sender::SenderPool};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

mod auth;
mod backup;
mod download;
mod drives;
mod import;
mod media;
mod sources;
mod surfaces;
mod sync;
mod upload;
mod vault;
mod vfs;

pub(crate) use media::is_image_name;
pub(crate) use media::is_video_name;

pub const MAX_PART_BYTES: i64 = 1900 * 1024 * 1024;
pub const LARGE_FILE_MAX_BYTES: i64 = 40 * 1024 * 1024 * 1024;
pub const MAX_PARTS: usize = 32;

/// The two drive channel shapes TDrive distinguishes — a personal
/// broadcast channel (encryption-eligible) vs a shared megagroup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriveKind {
    Personal,
    Shared,
}

impl DriveKind {
    /// TDrive's channel-type string on the wire/UI boundary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "broadcast",
            Self::Shared => "megagroup",
        }
    }

    /// Personal drives are the only encryption-eligible surface.
    pub fn is_personal(self) -> bool {
        matches!(self, Self::Personal)
    }
}

#[derive(Debug, Clone)]
pub struct ChannelInfo {
    pub id: i64,
    pub access_hash: i64,
    pub title: String,
    pub kind: DriveKind,
}

#[derive(Debug, Clone)]
pub struct UserInfo {
    pub user_id: i64,
    pub display_name: String,
    pub username: String,
}

#[derive(Debug, Clone)]
pub enum InviteCheck {
    AlreadyJoined(ChannelInfo),
    RequestNeeded { title: String },
    Open { title: String },
}

#[derive(Debug, Clone)]
pub struct JoinRequestInfo {
    pub user_id: i64,
    pub access_hash: i64,
    pub display_name: String,
    pub username: String,
    pub requested_at: i64,
    pub about: String,
}

#[derive(Debug, Clone)]
pub struct BackupSourceInfo {
    pub id: String,
    pub kind: String,
    pub root: PathBuf,
    pub name: String,
    pub enabled: bool,
    pub scan_complete: bool,
}

#[derive(Debug, Clone)]
pub struct BackupJobInfo {
    pub key: String,
    pub source_id: String,
    pub asset_id: String,
    pub path: PathBuf,
    pub name: String,
    pub media_type: String,
    pub rel_dir: String,
    pub size: i64,
    pub status: BackupJobStatus,
    pub attempts: u32,
    pub next_attempt_at: i64,
    pub last_error: String,
    pub remote_message_id: i64,
}

#[derive(Debug, Clone)]
pub struct BackupStatusReport {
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
    pub sources: Vec<BackupSourceInfo>,
    /// Bounded actionable-job preview (active/error/held/missing rows, newest
    /// first). Counts above are always exact; complete receipts and ordinary
    /// pending discoveries are not copied into every status event.
    pub jobs: Vec<BackupJobInfo>,
}

/// Internal result classification reported by a backup upload task. Only a
/// positive remote message id is a receipt; the uncertain state is what keeps
/// automatic retry from blindly duplicating a Telegram object send.
#[derive(Debug)]
pub enum BackupUploadOutcome {
    Complete { message_id: i64 },
    NotStarted,
    Failed { error: String },
    Uncertain { error: String },
}

#[derive(Debug)]
pub enum Command {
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
        require_approval: bool,
    },
    ExportInvite {
        require_approval: bool,
    },
    EmptyTrash,
    /// Scan the op log and physically delete messages whose objects were
    /// created and later hard-deleted — dead weight in the channel.
    OptimizeDrive,
    /// Execute the plan staged by OptimizeDrive.
    OptimizeApply,
    OpenChannel {
        id: i64,
        access_hash: i64,
        title: String,
        kind: DriveKind,
    },
    Sync,
    Upload {
        path: PathBuf,
        parent: String,
    },
    /// Upload picked files/folders. `wrap = Some(name)` nests
    /// everything in one new folder; `None` lands items as-is — files
    /// land directly, picked dirs become same-named folders keeping
    /// their subtree.
    UploadItems {
        items: Vec<PathBuf>,
        parent: String,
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
    /// 7z-archive picked items, then upload the archive.
    UploadArchive {
        items: Vec<PathBuf>,
        name: String,
        parent: String,
        /// `7z -p` password — also enables header encryption
        /// (`-mhe`) so even filenames stay hidden.
        password: Option<String>,
    },
    /// Import a zip/tar/tgz archive either as one opaque uploaded file or
    /// by extracting it and recreating its tree under `parent`.
    ImportArchive {
        path: PathBuf,
        parent: String,
        mode: ArchiveImportMode,
        folder_policy: FolderCollisionPolicy,
        file_policy: FileCollisionPolicy,
    },
    /// Collision-aware dry-run preview for archive/folder imports. `id` is
    /// caller-minted so clients can correlate the asynchronous ImportPlan.
    PlanImport {
        id: String,
        paths: Vec<PathBuf>,
        parent: String,
        extract_archives: bool,
    },
    SetUploadLimit {
        n: usize,
    },
    ResumeUploads,
    Download {
        file_id: String,
        dest: PathBuf,
    },
    Mkdir {
        parent: String,
        name: String,
    },
    /// Mkdir with a caller-minted id — "move to new folder" needs the
    /// id up front to route the moves.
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
    /// Deep-copy `obj` under `parent` — folders recurse with fresh ids;
    /// files rebind their existing bodies, nothing re-uploads.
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
    Unlock {
        password: String,
    },
    Lock,
    EnableEncryption {
        password: String,
        hint: String,
    },
    JoinInvite {
        link: String,
    },
    CheckInvite {
        hash: String,
        reply: std::sync::mpsc::Sender<Result<InviteCheck, String>>,
    },
    ListJoinRequests {
        reply: std::sync::mpsc::Sender<Result<Vec<JoinRequestInfo>, String>>,
    },
    HideJoinRequest {
        user_id: i64,
        access_hash: i64,
        approve: bool,
        reply: std::sync::mpsc::Sender<Result<(), String>>,
    },
    LeaveChannel {
        id: i64,
        access_hash: i64,
        reply: std::sync::mpsc::Sender<Result<(), String>>,
    },
    Whoami {
        reply: std::sync::mpsc::Sender<Result<UserInfo, String>>,
    },
    /// Stream a logical file's plaintext in bounded chunks (daemon cat).
    Cat {
        file_id: String,
        chunks: std::sync::mpsc::Sender<Result<Vec<u8>, String>>,
    },
    FetchThumbnail {
        file_id: String,
    },
    /// Read one keyset page from the recursive drive media projection.
    GalleryPage {
        request_id: String,
        filter: MediaFilter,
        cursor: Option<String>,
        limit: usize,
    },
    /// Fetch a viewable rendition (1600px preview preferred) for the
    /// in-app file viewer, falling back to the raw body for images.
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
    /// Fetch locally persisted resume state for one object.
    GetPlaybackPosition {
        drive_id: i64,
        object_id: String,
    },
    /// Persist resume state for one object on this device.
    SetPlaybackPosition {
        drive_id: i64,
        object_id: String,
        position_seconds: f64,
        duration_seconds: f64,
    },
    /// Write op issued by the WebDAV server; reply carries the result.
    VfsWrite {
        op: VfsOp,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    BackupPhotos {
        paths: Vec<PathBuf>,
    },
    /// Add or update a recursive photo/video backup source.
    BackupAddSource {
        path: PathBuf,
        name: Option<String>,
    },
    BackupRemoveSource {
        source_id: String,
    },
    BackupConfigure {
        enabled: bool,
        photos: bool,
        videos: bool,
        destination_parent: String,
    },
    /// Persisted queue-level pause/resume. Pause also cancels active backup
    /// transfers; resume is the only action that clears the durable choice.
    BackupPause,
    BackupResume,
    /// Explicitly retry every error/paused/missing job, or one job when `key`
    /// is supplied. Retry resets attempt counters.
    BackupRetry {
        key: Option<String>,
    },
    BackupStatus,
    Mount {
        dir: PathBuf,
    },
    Unmount,
    /// Continuous photo backup — watch a folder for new images.
    WatchBackup {
        dir: PathBuf,
    },
    BackupTick,
    /// Register local↔remote sync pair and upload what's new.
    AddSyncPair {
        local: PathBuf,
        remote: String,
    },
    LiveSync,
    SignOut,
    /// Emit the account registry to the UI.
    ListAccounts,
    /// Tear down the session, repoint the active slot, reconnect.
    SwitchAccount {
        id: String,
    },
    /// Fresh empty slot → phone-login flow; labelled after sign-in.
    AddAccount,
    /// Drop `id`'s registry entry and wipe its data dir.
    RemoveAccount {
        id: String,
    },
    /// Bounded scan of readable Telegram dialogs that can become media sources.
    SourceCandidates,
    /// Emit persisted source connections and their local organization.
    SourcesList,
    SourceConnect {
        kind: srcs::SourcePeerKind,
        id: i64,
        access_hash: i64,
    },
    SourceConnectPublic {
        input: String,
    },
    SourceDisconnect {
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
    },
    SourceGroupSave {
        group_id: Option<String>,
        name: String,
    },
    SourceGroupDelete {
        group_id: String,
    },
    SourceMoveGroup {
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        group_id: Option<String>,
    },
    SourceBrowse {
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        offset_id: i64,
        limit: usize,
        media_kind: String,
        query: String,
        topic_id: i64,
    },
    SourceTopics {
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        query: String,
        offset_date: i64,
        offset_id: i64,
        offset_topic: i64,
        limit: usize,
    },
    SourceStream {
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
    },
    SourceSave {
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
        parent: String,
        identity: String,
    },
    /// Download source media to transfer-owned staging and re-upload it
    /// through the encrypted, journaled upload pipeline.
    SourceSaveEncrypted {
        kind: srcs::SourcePeerKind,
        id: i64,
        generation: String,
        msg_id: i64,
        parent: String,
        identity: String,
    },
    // Internal task→worker messages — spawned transfers report journal
    // and namespace mutations through the loop so state stays owned here.
    /// A locally-emitted op that must be folded into the namespace.
    OpApplied {
        header: String,
        msg_id: i64,
    },
    UploadPartConfirmed {
        uuid: String,
        pix: i32,
        msg_id: i64,
    },
    /// Insert an upload job minted inside a detached transfer task.
    UploadJobStarted {
        job: UploadJob,
    },
    /// Replace/create the MTProto upload session for a single body
    /// (`part_index = -1`) or one multipart part. Critical callers carry an
    /// acknowledgement so no chunk is sent before the session is durable.
    UploadSessionPatch {
        uuid: String,
        part_index: i32,
        session: TelegramUploadSession,
        ack: Option<tokio::sync::oneshot::Sender<bool>>,
    },
    /// A Telegram upload chunk was accepted by the server. The sender waits
    /// for `ack` so chunk receipts are durable before upload progress depends
    /// on them across a restart.
    UploadChunkConfirmed {
        uuid: String,
        part_index: i32,
        receipt: UploadChunkReceipt,
        ack: tokio::sync::oneshot::Sender<bool>,
    },
    UploadJobPatch {
        uuid: String,
        local_path: Option<PathBuf>,
        stored_size: Option<i64>,
        parts: Option<Vec<PartReceipt>>,
        enc_salt_b64: Option<String>,
        enc_header_b64: Option<String>,
        manifest_msg_id: Option<i64>,
        paused: Option<bool>,
        ack: Option<tokio::sync::oneshot::Sender<bool>>,
    },
    DlConfirmed {
        file_id: String,
        written: i64,
    },
    TransferDone {
        id: String,
    },
    /// A pending-join poll resolved — open the approved shared drive.
    JoinApproved {
        id: i64,
        access_hash: i64,
        title: String,
        kind: DriveKind,
    },
    /// Scanner discovered one file belonging to a queued batch.
    BatchFileDiscovered {
        batch_id: String,
        path: PathBuf,
        parent: String,
    },
    BatchScanDone {
        batch_id: String,
        error: Option<String>,
    },
    /// Upload byte progress mirrored back through the worker so batch
    /// aggregates stay owned in one place even though tasks emit UI events.
    UploadFileProgress {
        key: String,
        sent: i64,
        total: i64,
    },
    TransferFailed {
        id: String,
        label: String,
        err: String,
    },
    /// Backup tasks report their classified outcome explicitly; the generic
    /// transfer-failure path cannot tell pre-send cancellation from an
    /// uncertain Telegram object send.
    BackupJobOutcome {
        drive_id: i64,
        key: String,
        outcome: BackupUploadOutcome,
    },
    /// One bounded discovery page emitted by a background source scan. The
    /// scanner supplies the cursor it expects so stale scans cannot overwrite
    /// a reset/re-added source out of order.
    BackupScanPage {
        drive_id: i64,
        source_id: String,
        scan_id: u64,
        expected_cursor: String,
        assets: Vec<BackupAsset>,
        /// Held until the worker commits the page; two permits total provide
        /// filesystem-to-queue backpressure for very large libraries.
        scan_permit: tokio::sync::OwnedSemaphorePermit,
    },
    BackupScanFinished {
        drive_id: i64,
        source_id: String,
        scan_id: u64,
        error: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct TransferUpdate {
    pub id: String,
    pub label: String,
    pub sent: i64,
    pub total: i64,
    pub state: TransferState,
}

#[derive(Debug, Clone)]
pub struct UploadBatchUpdate {
    pub id: String,
    pub state: UploadBatchState,
    pub total_files: usize,
    pub completed_files: usize,
    pub failed_files: usize,
    pub cancelled_files: usize,
    pub total_bytes: i64,
    pub sent_bytes: i64,
    pub bytes_per_sec: i64,
    pub files: Vec<UploadBatchFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    Active,
    Paused,
    Done,
    Failed,
}

#[derive(Debug, Clone)]
pub enum Event {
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
    Channels(Vec<ChannelInfo>),
    ChannelOpened {
        info: ChannelInfo,
        pending_uploads: usize,
    },
    Namespace(Arc<Namespace>),
    Transfer(TransferUpdate),
    /// Aggregate extraction/import progress, distinct from the per-file
    /// Transfer rows emitted while each extracted file uploads.
    ImportProgress(ImportProgressUpdate),
    /// Final import accounting, including bounded per-file failure samples.
    ImportFinished(ImportExecutionSummary),
    ImportPlan {
        id: String,
        plan: ImportPlan,
    },
    UploadBatch(UploadBatchUpdate),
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
    JoinRequests(Vec<JoinRequestInfo>),
    ShareActionResult {
        action: String,
        success: bool,
        message: String,
    },
    GalleryPage {
        request_id: String,
        page: MediaPage,
    },
    ThumbnailReady {
        file_id: String,
        path: PathBuf,
    },
    ThumbnailFailed {
        file_id: String,
    },
    PreviewReady {
        file_id: String,
        path: PathBuf,
    },
    PreviewFailed {
        file_id: String,
    },
    /// Sync started/finished — drives the UI's fetch indicator.
    SyncState {
        active: bool,
    },
    /// Transient status line (e.g. flood-wait notices).
    Status {
        message: String,
    },
    /// OptimizeDrive finished scanning — how many channel messages are
    /// dead ops/orphaned bodies eligible for deletion.
    OptimizePlan {
        dead: usize,
        scanned: usize,
    },
    StreamUrl {
        url: String,
        /// ffmpeg copy-only fMP4/HLS master for containers browsers cannot
        /// direct-stream; absent for direct-compatible files.
        hls_url: Option<String>,
        /// Best stored video preview frame endpoint, when a rendition exists.
        preview_url: Option<String>,
        mime_type: String,
        ffmpeg_available: bool,
    },
    PlaybackPosition {
        drive_id: i64,
        object_id: String,
        position: Option<crate::playback::PlaybackPosition>,
    },
    SourceCandidates(Vec<srcs::SourceCandidate>),
    SourcesList {
        sources: Vec<srcs::SourceConnection>,
        organization: srcs::SourceOrganization,
    },
    SourceConnected(srcs::SourceConnection),
    SourceDisconnected {
        peer_kind: srcs::SourcePeerKind,
        peer_id: i64,
        generation: String,
    },
    SourceOrganization(srcs::SourceOrganization),
    SourceMediaPage(srcs::SourceMediaPage),
    SourceTopicPage(srcs::SourceTopicPage),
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
        dir: Option<PathBuf>,
        /// Attach/detach failure surfaced on the mount lifecycle itself;
        /// mounted and cleanly unmounted states leave this empty.
        error: Option<String>,
    },
    /// Account registry + the active slot — emitted on spawn, login,
    /// switch and removal.
    Accounts {
        accounts: Vec<config::AccountMeta>,
        active: Option<String>,
    },
    /// Durable photo/video backup queue state for the currently open drive.
    BackupStatus(BackupStatusReport),
    SignedOut,
}

/// FLOOD_WAIT is a scheduling signal, not a failure — a storage client
/// must always sleep it out rather than kill the transfer. We sleep the
/// exact requested duration with no try cap (Telegram's waits escalate
/// for hours; giving up means lost uploads), retry I/O blips briefly,
/// and propagate everything else. Each wait is surfaced as a Status so
/// the UI can show "rate-limited — resuming in Ns" instead of looking
/// frozen.
struct FloodSleep {
    tx: async_channel::Sender<Event>,
    /// The countdown emitter for the latest wait — a new flood wait
    /// replaces it so two waiting requests never interleave stale
    /// seconds in the status line.
    countdown: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
}

impl grammers_client::sender::RetryPolicy for FloodSleep {
    fn should_retry(
        &self,
        ctx: &grammers_client::sender::RetryContext,
    ) -> std::ops::ControlFlow<(), std::time::Duration> {
        use grammers_client::sender::InvocationError;
        match &ctx.error {
            InvocationError::Rpc(e) if e.code == 420 => {
                let secs = (e.value.unwrap_or(60) as u64).clamp(1, 86_400);
                if let Some(h) = self.countdown.lock().unwrap().take() {
                    h.abort();
                }
                let tx = self.tx.clone();
                let task = tokio::spawn(async move {
                    for left in (1..=secs).rev() {
                        let _ = tx
                            .send(Event::Status {
                                message: format!("rate-limited — resuming in {left}s"),
                            })
                            .await;
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                    let _ = tx
                        .send(Event::Status {
                            message: "rate limit lifted — resuming".into(),
                        })
                        .await;
                });
                *self.countdown.lock().unwrap() = Some(task.abort_handle());
                std::ops::ControlFlow::Continue(std::time::Duration::from_secs(secs))
            }
            InvocationError::Io(_) if ctx.fail_count.get() < 120 => {
                std::ops::ControlFlow::Continue(std::time::Duration::from_secs(1))
            }
            _ => std::ops::ControlFlow::Break(()),
        }
    }
}

pub struct Handle {
    pub tx: mpsc::UnboundedSender<Command>,
    pub rx: async_channel::Receiver<Event>,
}

pub fn spawn() -> Handle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Command>();
    let (ev_tx, ev_rx) = async_channel::unbounded::<Event>();
    let cmd_tx_worker = cmd_tx.clone();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            // Grammers' recursive TL deserialization (nested Update vectors
            // in Updates responses) overflows the default 2 MiB stack.
            .thread_stack_size(16 * 1024 * 1024)
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async move {
            // Registry + legacy-layout migration must finish before any
            // path fn resolves — they all hang off the active slot.
            if let Err(e) = config::init_accounts() {
                let _ = ev_tx.try_send(Event::Error {
                    context: "accounts",
                    message: e.to_string(),
                });
            }
            #[cfg(target_os = "windows")]
            if let Err(e) = crate::mountos::cleanup_recorded_mount() {
                let _ = ev_tx.try_send(Event::Error {
                    context: "mount",
                    message: format!("stale Windows mount cleanup: {e:#}"),
                });
            }
            // Periodic backup watcher — the poll loop TDrive runs for its
            // photo-backup lifecycle.
            {
                let tx = cmd_tx_worker.clone();
                tokio::spawn(async move {
                    let mut iv = tokio::time::interval(std::time::Duration::from_secs(60));
                    loop {
                        iv.tick().await;
                        if tx.send(Command::BackupTick).is_err() {
                            return;
                        }
                    }
                });
            }
            let mut worker = Worker {
                cmd_tx: cmd_tx_worker,
                client: None,
                pool_runner: None,
                api_id: 0,
                api_hash: String::new(),
                login_token: None,
                password_token: None,
                peer_cell: Arc::new(Mutex::new(None)),
                channel_id: 0,
                namespace: Arc::new(Namespace::new()),
                master_key: Arc::new(Mutex::new(None)),
                actor_id: 0,
                channel_kind: DriveKind::Personal,
                paused_downloads: std::collections::HashSet::new(),
                paused_uploads: std::collections::HashSet::new(),
                cancelled: std::collections::HashSet::new(),
                pending_optimize: Vec::new(),
                reserved_names: std::collections::HashSet::new(),
                op_pace: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
                live_sync_queued: Default::default(),
                ns_shared: Arc::new(Mutex::new(Arc::new(Namespace::new()))),
                #[cfg(target_os = "linux")]
                fuse_session: None,
                #[cfg(target_os = "windows")]
                windows_mount: None,
                thumb_sem: Arc::new(tokio::sync::Semaphore::new(8)),
                upload_sem: Arc::new(tokio::sync::Semaphore::new(
                    config::AppConfig::load()
                        .ok()
                        .flatten()
                        .map(|c| c.upload_limit)
                        .unwrap_or_else(crate::config::default_upload_limit)
                        .max(1),
                )),
                upload_limit: config::AppConfig::load()
                    .ok()
                    .flatten()
                    .map(|c| c.upload_limit)
                    .unwrap_or_else(crate::config::default_upload_limit)
                    .max(1),
                upload_queue: UploadQueue::default(),
                batch_meter: HashMap::new(),
                vault_notify: Arc::new(tokio::sync::Notify::new()),
                cancels: HashMap::new(),
                last_live_sync: std::time::Instant::now() - std::time::Duration::from_secs(10),
                journal_path: config::journal_path()
                    .unwrap_or_else(|_| std::env::temp_dir().join("tdrive-journal.json")),
                journal: Journal::default(),
                sources: config::sources_path()
                    .map(|p| srcs::SourcesStore::load(&p))
                    .unwrap_or_default(),
                source_candidates_cache: HashMap::new(),
                playback_positions: crate::playback::PlaybackStore::load(
                    config::playback_positions_path().unwrap_or_else(|_| {
                        std::env::temp_dir().join("tdrive-playback_positions.json")
                    }),
                    crate::playback::PLAYBACK_POSITION_CAP,
                ),
                backup_ledger: None,
                backup_active: std::collections::HashSet::new(),
                backup_scanning: std::collections::HashMap::new(),
                rx: cmd_rx,
                tx: ev_tx,
            };
            worker.journal = Journal::load(&worker.journal_path);
            worker.run().await;
        });
    });

    Handle {
        tx: cmd_tx,
        rx: ev_rx,
    }
}

/// Clones handed to a spawned transfer task — everything it needs to do
/// IO off the command loop. Journal/namespace mutations are reported
/// back as Commands so the worker keeps sole ownership of that state.
#[derive(Clone)]
struct TransferCtx {
    remote: Remote,
    /// Drive pinned at spawn — an in-flight transfer finishes on the
    /// drive it started on even if the user switches channels.
    peer: PeerRef,
    tx: async_channel::Sender<Event>,
    cmd: mpsc::UnboundedSender<Command>,
    token: CancellationToken,
    upload_sem: Arc<tokio::sync::Semaphore>,
    vault_notify: Arc<tokio::sync::Notify>,
}

impl TransferCtx {
    fn emit(&self, ev: Event) {
        let _ = self.tx.try_send(ev);
    }
    fn update(&self, id: &str, label: &str, sent: i64, total: i64, state: TransferState) {
        self.emit(Event::Transfer(TransferUpdate {
            id: id.to_string(),
            label: label.to_string(),
            sent,
            total,
            state,
        }));
        if let Some(TransferTarget::Upload(uuid)) = parse_transfer_id(id) {
            self.journal(Command::UploadFileProgress {
                key: uuid,
                sent,
                total,
            });
        }
    }
    fn journal(&self, c: Command) {
        let _ = self.cmd.send(c);
    }
    fn op_applied(&self, header: String, msg_id: i64) {
        self.journal(Command::OpApplied { header, msg_id });
    }
    async fn send_op(&self, header: &str) -> Result<i64> {
        self.remote.send_op(self.peer, header).await
    }

    /// Wait for vault unlock without failing a resumable encrypted transfer.
    /// Cancellation still wins immediately; unlock wakes every waiting task.
    async fn wait_for_master_key(&self) -> Result<[u8; crypto::MASTER_KEY_LEN]> {
        if let Some(key) = self.remote.master_key() {
            return Ok(key);
        }
        self.emit(Event::Status {
            message: "encrypted upload waiting for vault unlock".into(),
        });
        loop {
            tokio::select! {
                _ = self.vault_notify.notified() => {
                    if let Some(key) = self.remote.master_key() {
                        return Ok(key);
                    }
                }
                // notify_waiters carries no permit; the slow recheck closes
                // the unlock-between-check-and-wait race without busy polling.
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                    if let Some(key) = self.remote.master_key() {
                        return Ok(key);
                    }
                }
                _ = self.token.cancelled() => {
                    anyhow::bail!("upload cancelled while waiting for vault unlock");
                }
            }
        }
    }
}

struct Worker {
    client: Option<Client>,
    /// Pool runner task — abort on reconnect so two connections never
    /// share one auth key (Telegram answers AUTH_KEY_DUPLICATED).
    pool_runner: Option<tokio::task::JoinHandle<()>>,
    api_id: i32,
    api_hash: String,
    login_token: Option<LoginToken>,
    password_token: Option<PasswordToken>,
    /// Current drive peer, shared with dav/stream/fuse so a
    /// channel switch repoints mounted surfaces live.
    peer_cell: Arc<Mutex<Option<PeerRef>>>,
    channel_id: i64,
    namespace: Arc<Namespace>,
    master_key: Arc<Mutex<Option<[u8; crypto::MASTER_KEY_LEN]>>>,
    /// Our own user id — adoption ownership checks.
    actor_id: i64,
    /// Encryption-eligibility: only personal (broadcast) drives.
    channel_kind: DriveKind,
    /// Paused downloads (transfer ids) — resume looks the job up
    /// in the journal, which still holds the destination.
    paused_downloads: std::collections::HashSet<String>,
    /// Paused uploads (transfer ids) — resume restarts the journaled job.
    paused_uploads: std::collections::HashSet<String>,
    /// User-cancelled ids — suppress the unwind's failure report the
    /// same way paused ids do.
    cancelled: std::collections::HashSet<String>,
    /// Message ids the optimize scan marked for deletion — apply only
    /// runs after the UI confirms this plan.
    pending_optimize: Vec<i64>,
    /// "parent\0name" already claimed this session — same-batch uploads
    /// would all pass a namespace check before the projection catches up.
    reserved_names: std::collections::HashSet<String>,
    /// Shared pacing gate for op sends — lives here because Remote is
    /// rebuilt per call.
    op_pace: std::sync::Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
    live_sync_queued: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Latest namespace snapshot shared with the WebDAV server.
    ns_shared: Arc<Mutex<Arc<Namespace>>>,
    /// Live FUSE mount session — dropping it unmounts.
    #[cfg(target_os = "linux")]
    fuse_session: Option<fuser::BackgroundSession>,
    /// Verified Windows drive-letter attachment — dropping it detaches best-effort.
    #[cfg(target_os = "windows")]
    windows_mount: Option<crate::mountos::MountedDrive>,
    /// Bounds concurrent thumbnail fetches — they spawn as tasks so the
    /// command loop stays free instead of serializing RTTs.
    thumb_sem: Arc<tokio::sync::Semaphore>,
    upload_sem: Arc<tokio::sync::Semaphore>,
    upload_limit: usize,
    upload_queue: UploadQueue,
    batch_meter: HashMap<String, (std::time::Instant, i64)>,
    vault_notify: Arc<tokio::sync::Notify>,
    cancels: HashMap<String, CancellationToken>,
    last_live_sync: std::time::Instant,
    journal: Journal,
    journal_path: PathBuf,
    /// Account-scoped connected media sources and local groups.
    sources: srcs::SourcesStore,
    /// Fresh dialog-picker metadata used to validate subsequent connects.
    source_candidates_cache: HashMap<(srcs::SourcePeerKind, i64), srcs::SourceCandidate>,
    playback_positions: crate::playback::PlaybackStore,
    /// Current drive's durable backup ledger; loaded on OpenChannel and
    /// dropped on account/session teardown.
    backup_ledger: Option<BackupLedger>,
    /// Job keys with an in-flight `backup:<key>` transfer task.
    backup_active: std::collections::HashSet<String>,
    /// Source ids with a background discovery scan emitting page commands,
    /// keyed to a generation so scans orphaned by account/drive switches
    /// cannot commit into their replacement.
    backup_scanning: std::collections::HashMap<String, u64>,
    rx: mpsc::UnboundedReceiver<Command>,
    tx: async_channel::Sender<Event>,
    cmd_tx: mpsc::UnboundedSender<Command>,
}

impl Worker {
    fn emit(&self, ev: Event) {
        let _ = self.tx.try_send(ev);
    }

    fn persist_journal(&self) -> Result<()> {
        self.journal.save(&self.journal_path)
    }

    fn save_journal(&self) {
        if let Err(e) = self.persist_journal() {
            self.emit(Event::Error {
                context: "journal",
                message: e.to_string(),
            });
        }
    }

    async fn run(&mut self) {
        self.emit_accounts();
        while let Some(cmd) = self.rx.recv().await {
            // Panics inside grammers (min entities, malformed TL) must not
            // unwind through the loop — a dead worker leaves the UI dumb.
            let res = std::panic::AssertUnwindSafe(self.handle(cmd))
                .catch_unwind()
                .await;
            match res {
                Ok(Err(e)) => self.emit(Event::Error {
                    context: "telegram",
                    message: format!("{e:#}"),
                }),
                Err(panic) => self.emit(Event::Error {
                    context: "panic",
                    message: format!("{panic:?}"),
                }),
                Ok(Ok(())) => {}
            }
        }
    }

    async fn handle(&mut self, cmd: Command) -> Result<()> {
        match cmd {
            Command::Connect { api_id, api_hash } => self.connect(api_id, api_hash).await,
            Command::RequestCode { phone } => self.request_code(phone).await,
            Command::SubmitCode { code } => self.submit_code(code).await,
            Command::SubmitPassword { password } => self.submit_password(password).await,
            Command::ListChannels => self.list_channels().await,
            Command::CreateChannel { title } => self.create_channel(title).await,
            Command::CreateSharedChannel {
                title,
                require_approval,
            } => {
                self.create_channel_inner(title, true, require_approval)
                    .await
            }
            Command::ExportInvite { require_approval } => {
                self.export_invite(require_approval).await
            }
            Command::EmptyTrash => self.empty_trash().await,
            Command::OptimizeDrive => self.optimize_scan().await,
            Command::OptimizeApply => self.optimize_apply().await,
            Command::OpenChannel {
                id,
                access_hash,
                title,
                kind,
            } => self.open_channel(id, access_hash, title, kind).await,
            Command::Sync => self.sync().await,
            Command::Upload { path, parent } => self.upload(path, parent).await,
            Command::UploadItems {
                items,
                parent,
                wrap,
            } => self.upload_items(items, parent, wrap).await,
            Command::PauseUploadBatch { id } => self.pause_upload_batch(&id),
            Command::ResumeUploadBatch { id } => self.resume_upload_batch(&id).await,
            Command::CancelUploadBatch { id } => self.cancel_upload_batch(&id).await,
            Command::RemoveUploadBatch { id } => self.remove_upload_batch(&id).await,
            Command::RetryUploadBatch { id } => self.retry_upload_batch(&id).await,
            Command::UploadArchive {
                items,
                name,
                parent,
                password,
            } => self.upload_archive(items, name, parent, password).await,
            Command::ImportArchive {
                path,
                parent,
                mode,
                folder_policy,
                file_policy,
            } => {
                self.import_archive(path, parent, mode, folder_policy, file_policy)
                    .await
            }
            Command::PlanImport {
                id,
                paths,
                parent,
                extract_archives,
            } => self.plan_import(id, paths, parent, extract_archives),
            Command::SetUploadLimit { n } => {
                let n = n.clamp(1, crate::config::MAX_UPLOAD_LIMIT);
                self.upload_sem = Arc::new(tokio::sync::Semaphore::new(n));
                self.upload_limit = n;
                if let Ok(Some(mut cfg)) = config::AppConfig::load() {
                    cfg.upload_limit = n;
                    let _ = cfg.save();
                }
                Ok(())
            }
            Command::ResumeUploads => self.resume_uploads().await,
            Command::Download { file_id, dest } => self.download(file_id, dest).await,
            Command::Mkdir { parent, name } => self.mkdir(parent, name).await,
            Command::MkdirId { id, parent, name } => self.mkdir_id(id, parent, name).await,
            Command::Rename { obj, name } => self.rename(obj, name).await,
            Command::Move { obj, parent } => self.move_obj(obj, parent).await,
            Command::Copy { obj, parent } => self.copy_obj(obj, parent).await,
            Command::Delete { obj } => self.delete(obj).await,
            Command::Restore { obj } => self.restore(obj).await,
            Command::Purge { obj } => self.purge(obj).await,
            Command::Cancel { id } => self.cancel(&id).await,
            Command::Unlock { password } => self.unlock(&password).await,
            Command::Lock => {
                // Locking revokes plaintext access, so mounted Explorer/FUSE
                // sessions must not survive as ambiguous half-readable drives.
                // A detach failure is reported but never keeps the vault open.
                match self.unmount_drive().await {
                    Ok(true) => self.emit(Event::MountState {
                        dir: None,
                        error: None,
                    }),
                    Ok(false) => {}
                    Err(e) => self.emit(Event::MountState {
                        dir: None,
                        error: Some(format!("unmount on lock: {e:#}")),
                    }),
                }
                *self.master_key.lock().unwrap() = None;
                self.emit_vault_state();
                self.emit_backup_status();
                Ok(())
            }
            Command::EnableEncryption { password, hint } => {
                self.enable_encryption(&password, &hint).await
            }
            Command::JoinInvite { link } => self.join_invite(&link).await,
            Command::CheckInvite { hash, reply } => {
                let res = self.check_invite(&hash).await.map_err(|e| format!("{e:#}"));
                let _ = reply.send(res);
                Ok(())
            }
            Command::ListJoinRequests { reply } => {
                let res = self
                    .list_join_requests()
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = reply.send(res);
                Ok(())
            }
            Command::HideJoinRequest {
                user_id,
                access_hash,
                approve,
                reply,
            } => {
                let res = self
                    .hide_join_request(user_id, access_hash, approve)
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = reply.send(res);
                Ok(())
            }
            Command::LeaveChannel {
                id,
                access_hash,
                reply,
            } => {
                let res = self
                    .leave_channel(id, access_hash)
                    .await
                    .map_err(|e| format!("{e:#}"));
                let _ = reply.send(res);
                Ok(())
            }
            Command::Whoami { reply } => {
                let res = self.whoami().await.map_err(|e| format!("{e:#}"));
                let _ = reply.send(res);
                Ok(())
            }
            Command::Cat { file_id, chunks } => self.spawn_cat(file_id, chunks),
            Command::FetchThumbnail { file_id } => self.spawn_thumbnail_fetch(&file_id),
            Command::GalleryPage {
                request_id,
                filter,
                cursor,
                limit,
            } => {
                let page =
                    self.namespace
                        .media_page(filter, cursor.as_deref(), limit.clamp(1, 512));
                self.emit(Event::GalleryPage { request_id, page });
                Ok(())
            }
            Command::FetchPreview { file_id } => self.spawn_preview_fetch(&file_id),
            Command::Adopt { msg_id, parent } => self.adopt(msg_id, parent).await,
            Command::Stream { obj } => self.stream(&obj).await,
            Command::GetPlaybackPosition {
                drive_id,
                object_id,
            } => {
                let position = self.playback_positions.get(drive_id, &object_id);
                self.emit(Event::PlaybackPosition {
                    drive_id,
                    object_id,
                    position,
                });
                Ok(())
            }
            Command::SetPlaybackPosition {
                drive_id,
                object_id,
                position_seconds,
                duration_seconds,
            } => {
                let event_object_id = object_id.clone();
                match self.playback_positions.set(
                    drive_id,
                    object_id,
                    position_seconds,
                    duration_seconds,
                ) {
                    Ok(position) => self.emit(Event::PlaybackPosition {
                        drive_id,
                        object_id: event_object_id,
                        position: Some(position),
                    }),
                    Err(e) => self.emit(Event::Error {
                        context: "playback",
                        message: format!("{e:#}"),
                    }),
                }
                Ok(())
            }
            Command::VfsWrite { op, reply } => {
                let _ = reply.send(self.dav_write(op).await.map_err(|e| format!("{e:#}")));
                Ok(())
            }
            Command::Pause { id } => self.pause(&id).await,
            Command::Resume { id } => self.resume(&id).await,
            Command::BackupPhotos { paths } => self.backup_photos(paths).await,
            Command::BackupAddSource { path, name } => self.backup_add_source(path, name).await,
            Command::BackupRemoveSource { source_id } => {
                self.backup_remove_source(&source_id).await
            }
            Command::BackupConfigure {
                enabled,
                photos,
                videos,
                destination_parent,
            } => {
                self.backup_configure(enabled, photos, videos, destination_parent)
                    .await
            }
            Command::BackupPause => self.backup_pause().await,
            Command::BackupResume => self.backup_resume().await,
            Command::BackupRetry { key } => self.backup_retry(key).await,
            Command::BackupStatus => {
                self.emit_backup_status();
                Ok(())
            }
            Command::WatchBackup { dir } => self.backup_add_source(dir, None).await,
            Command::BackupTick => {
                self.backup_tick().await?;
                self.sync_tick().await
            }
            Command::AddSyncPair { local, remote } => self.add_sync_pair(local, remote).await,
            Command::Mount { dir } => match self.mount_drive(dir).await {
                Ok(()) => Ok(()),
                Err(e) => {
                    let message = format!("{e:#}");
                    self.emit(Event::MountState {
                        dir: None,
                        error: Some(message),
                    });
                    Ok(())
                }
            },
            Command::Unmount => match self.unmount_drive().await {
                Ok(_) => {
                    self.emit(Event::MountState {
                        dir: None,
                        error: None,
                    });
                    Ok(())
                }
                Err(e) => {
                    let message = format!("{e:#}");
                    self.emit(Event::MountState {
                        dir: None,
                        error: Some(message),
                    });
                    Ok(())
                }
            },
            Command::LiveSync => self.live_sync().await,
            Command::SignOut => self.sign_out().await,
            Command::ListAccounts => {
                self.emit_accounts();
                Ok(())
            }
            Command::SwitchAccount { id } => self.switch_account(&id).await,
            Command::AddAccount => self.add_account().await,
            Command::RemoveAccount { id } => self.remove_account(&id).await,
            Command::SourceCandidates => self.source_candidates().await,
            Command::SourcesList => self.sources_list(),
            Command::SourceConnect {
                kind,
                id,
                access_hash,
            } => self.source_connect(kind, id, access_hash).await,
            Command::SourceConnectPublic { input } => self.source_connect_public(input).await,
            Command::SourceDisconnect {
                kind,
                id,
                generation,
            } => self.source_disconnect(kind, id, generation),
            Command::SourceGroupSave { group_id, name } => self.source_group_save(group_id, name),
            Command::SourceGroupDelete { group_id } => self.source_group_delete(group_id),
            Command::SourceMoveGroup {
                kind,
                id,
                generation,
                group_id,
            } => self.source_move_group(kind, id, generation, group_id),
            Command::SourceBrowse {
                kind,
                id,
                generation,
                offset_id,
                limit,
                media_kind,
                query,
                topic_id,
            } => {
                self.source_browse(
                    kind, id, generation, offset_id, limit, media_kind, query, topic_id,
                )
                .await
            }
            Command::SourceTopics {
                kind,
                id,
                generation,
                query,
                offset_date,
                offset_id,
                offset_topic,
                limit,
            } => {
                self.source_topics(
                    kind,
                    id,
                    generation,
                    query,
                    offset_date,
                    offset_id,
                    offset_topic,
                    limit,
                )
                .await
            }
            Command::SourceStream {
                kind,
                id,
                generation,
                msg_id,
            } => self.source_stream(kind, id, generation, msg_id).await,
            Command::SourceSave {
                kind,
                id,
                generation,
                msg_id,
                parent,
                identity,
            } => {
                self.source_save(kind, id, generation, msg_id, parent, identity)
                    .await
            }
            Command::SourceSaveEncrypted {
                kind,
                id,
                generation,
                msg_id,
                parent,
                identity,
            } => {
                self.source_save_encrypted(kind, id, generation, msg_id, parent, identity)
                    .await
            }
            Command::OpApplied { header, msg_id } => {
                let mut ns = (*self.namespace).clone();
                if !ns.apply_message(msg_id, &header) {
                    self.emit(Event::Error {
                        context: "projection",
                        message: format!("locally-emitted op at {msg_id} failed to apply"),
                    });
                }
                self.namespace = Arc::new(ns);
                self.save_namespace();
                self.push_namespace();
                Ok(())
            }
            Command::UploadPartConfirmed { uuid, pix, msg_id } => {
                if let Some(j) = self
                    .journal
                    .uploads
                    .iter_mut()
                    .find(|j| j.upload_uuid == uuid)
                {
                    if let Some(p) = j.parts.get_mut(pix as usize) {
                        p.msg_id = Some(msg_id);
                    }
                }
                self.save_journal();
                Ok(())
            }
            Command::UploadJobStarted { job } => {
                if !self
                    .journal
                    .uploads
                    .iter()
                    .any(|j| j.upload_uuid == job.upload_uuid)
                {
                    self.journal.uploads.push(job);
                    self.save_journal();
                }
                Ok(())
            }
            Command::UploadSessionPatch {
                uuid,
                part_index,
                session,
                ack,
            } => {
                let mut ok = false;
                if let Some(j) = self
                    .journal
                    .uploads
                    .iter_mut()
                    .find(|j| j.upload_uuid == uuid)
                {
                    if part_index < 0 {
                        j.single_session = Some(session);
                        ok = true;
                    } else if let Some(p) = j.parts.get_mut(part_index as usize) {
                        p.session = Some(session);
                        ok = true;
                    }
                }
                if ok {
                    if let Err(e) = self.persist_journal() {
                        ok = false;
                        self.emit(Event::Error {
                            context: "journal",
                            message: e.to_string(),
                        });
                    }
                }
                if let Some(ack) = ack {
                    let _ = ack.send(ok);
                }
                Ok(())
            }
            Command::UploadChunkConfirmed {
                uuid,
                part_index,
                receipt,
                ack,
            } => {
                let mut ok = false;
                if let Some(j) = self
                    .journal
                    .uploads
                    .iter_mut()
                    .find(|j| j.upload_uuid == uuid)
                {
                    let session = if part_index < 0 {
                        j.single_session.as_mut()
                    } else {
                        j.parts
                            .get_mut(part_index as usize)
                            .and_then(|p| p.session.as_mut())
                    };
                    if let Some(session) = session {
                        ok = session.record(receipt);
                    }
                }
                if ok {
                    if let Err(e) = self.persist_journal() {
                        ok = false;
                        self.emit(Event::Error {
                            context: "journal",
                            message: e.to_string(),
                        });
                    }
                }
                let _ = ack.send(ok);
                Ok(())
            }
            Command::UploadJobPatch {
                uuid,
                local_path,
                stored_size,
                parts,
                enc_salt_b64,
                enc_header_b64,
                manifest_msg_id,
                paused,
                ack,
            } => {
                let mut ok = false;
                if let Some(j) = self
                    .journal
                    .uploads
                    .iter_mut()
                    .find(|j| j.upload_uuid == uuid)
                {
                    if let Some(path) = local_path {
                        j.local_path = path;
                    }
                    if let Some(size) = stored_size {
                        j.stored_size = size;
                    }
                    if let Some(receipts) = parts {
                        j.parts = receipts;
                    }
                    if let Some(salt) = enc_salt_b64 {
                        j.enc_salt_b64 = salt;
                    }
                    if let Some(header) = enc_header_b64 {
                        j.enc_header_b64 = header;
                    }
                    if let Some(id) = manifest_msg_id {
                        j.manifest_msg_id = Some(id);
                    }
                    if let Some(p) = paused {
                        j.paused = p;
                    }
                    ok = true;
                }
                if ok {
                    if let Err(e) = self.persist_journal() {
                        ok = false;
                        self.emit(Event::Error {
                            context: "journal",
                            message: e.to_string(),
                        });
                    }
                }
                if let Some(ack) = ack {
                    let _ = ack.send(ok);
                }
                Ok(())
            }
            Command::DlConfirmed { file_id, written } => {
                if let Some(j) = self
                    .journal
                    .downloads
                    .iter_mut()
                    .find(|j| j.file_id == file_id)
                {
                    j.confirmed_bytes = written;
                }
                self.save_journal();
                Ok(())
            }
            Command::JoinApproved {
                id,
                access_hash,
                title,
                kind,
            } => {
                self.open_channel(id, access_hash, title, kind).await?;
                self.list_channels().await
            }
            Command::BatchFileDiscovered {
                batch_id,
                path,
                parent,
            } => {
                if self
                    .upload_queue
                    .get(&batch_id)
                    .is_none_or(|b| b.state.is_terminal())
                {
                    return Ok(());
                }
                let bytes_total = std::fs::metadata(&path)
                    .map(|m| m.len() as i64)
                    .unwrap_or(0);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "unnamed".into());
                let file = UploadBatchFile {
                    key: uuid::Uuid::new_v4().to_string(),
                    path,
                    parent,
                    name,
                    state: UploadFileState::Pending,
                    bytes_total,
                    bytes_sent: 0,
                    error: None,
                };
                self.upload_queue.add_file(&batch_id, file)?;
                self.emit_batch_update(&batch_id);
                self.pump_batch_files(&batch_id).await?;
                Ok(())
            }
            Command::BatchScanDone { batch_id, error } => {
                self.upload_queue.scan_done(&batch_id, error.clone())?;
                if let Some(error) = error {
                    self.emit(Event::Error {
                        context: "upload",
                        message: error,
                    });
                }
                self.finish_batch_if_ready(&batch_id).await?;
                Ok(())
            }
            Command::UploadFileProgress { key, sent, total } => {
                if let Some(batch_id) = self.upload_queue.file_progress(&key, sent, total) {
                    self.emit_batch_update(&batch_id);
                }
                Ok(())
            }
            Command::TransferDone { id } => {
                self.cancels.remove(&id);
                match parse_transfer_id(&id) {
                    Some(TransferTarget::Upload(uuid)) => {
                        self.journal.uploads.retain(|j| j.upload_uuid != uuid);
                        self.paused_uploads.remove(&id);
                        if let Ok(Some(batch_id)) =
                            self.upload_queue
                                .mark_file(&uuid, UploadFileState::Done, None)
                        {
                            self.pump_batch_files(&batch_id).await?;
                            self.finish_batch_if_ready(&batch_id).await?;
                        }
                    }
                    Some(TransferTarget::Download(fid)) => {
                        self.journal.downloads.retain(|j| j.file_id != fid)
                    }
                    None => {}
                }
                self.save_journal();
                Ok(())
            }
            Command::TransferFailed { id, label, err } => {
                self.cancels.remove(&id);
                if let Some(key) = id.strip_prefix("backup:") {
                    // Backup tasks normally report a classified outcome first.
                    // This fallback covers a panic or unexpected early unwind:
                    // the row must never remain permanently "uploading".
                    if self.backup_active.remove(key) {
                        if let Some(ledger) = self.backup_ledger.as_mut() {
                            if ledger
                                .job(key)
                                .map(|j| j.status == BackupJobStatus::Uploading)
                                .unwrap_or(false)
                            {
                                let _ = ledger.hold_uncertain_job(
                                    key,
                                    "upload interrupted; remote outcome unknown",
                                    ops::unix_now(),
                                );
                            }
                        }
                        self.emit_backup_status();
                        self.pump_backup_queue().await?;
                    }
                    return Ok(());
                }
                // A pause also unwinds as an error — don't overwrite the
                // Paused state the pause() handler already set.
                let suspended =
                    self.paused_downloads.contains(&id) || self.paused_uploads.contains(&id);
                let was_cancelled = self.cancelled.remove(&id);
                if let Some(TransferTarget::Upload(uuid)) = parse_transfer_id(&id) {
                    let state = if suspended {
                        UploadFileState::Paused
                    } else if was_cancelled {
                        UploadFileState::Cancelled
                    } else {
                        UploadFileState::Failed
                    };
                    if let Ok(Some(batch_id)) = self.upload_queue.mark_file(
                        &uuid,
                        state,
                        (!suspended && !was_cancelled).then(|| err.clone()),
                    ) {
                        self.pump_batch_files(&batch_id).await?;
                        self.finish_batch_if_ready(&batch_id).await?;
                    }
                }
                if !suspended && !was_cancelled {
                    self.emit(Event::Error {
                        context: "transfer",
                        message: format!("{label}: {err}"),
                    });
                    self.emit(Event::Transfer(TransferUpdate {
                        id: id.clone(),
                        label,
                        sent: 0,
                        total: 0,
                        state: TransferState::Failed,
                    }));
                }
                Ok(())
            }
            Command::BackupJobOutcome {
                drive_id,
                key,
                outcome,
            } => self.backup_job_outcome(drive_id, key, outcome).await,
            Command::BackupScanPage {
                drive_id,
                source_id,
                scan_id,
                expected_cursor,
                assets,
                scan_permit,
            } => {
                self.backup_scan_page(drive_id, source_id, scan_id, expected_cursor, assets, scan_permit)
                    .await
            }
            Command::BackupScanFinished {
                drive_id,
                source_id,
                scan_id,
                error,
            } => self.backup_scan_finished(drive_id, source_id, scan_id, error).await,
        }
    }

    /// Bundle the worker's shared handles for a detached transfer task.
    fn transfer_ctx(&self, token: CancellationToken) -> Result<TransferCtx> {
        Ok(TransferCtx {
            remote: self.remote()?,
            peer: self.channel()?,
            tx: self.tx.clone(),
            cmd: self.cmd_tx.clone(),
            token,
            upload_sem: self.upload_sem.clone(),
            vault_notify: self.vault_notify.clone(),
        })
    }

    /// Which job family a transfer id refers to — `up:` vs `dl:` is the
    /// whole convention, and it only exists here.
    // (free fns at module bottom)
    /// Mint the cancellation token, register it under `id`, and spawn —
    /// every cancellable transfer goes through here so pause/cancel can
    /// always find the token the task actually checks.
    fn spawn_cancellable<F, Fut>(&mut self, id: &str, label: &str, f: F) -> Result<()>
    where
        F: FnOnce(TransferCtx) -> Fut,
        Fut: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        let token = CancellationToken::new();
        self.cancels.insert(id.to_string(), token.clone());
        let ctx = self.transfer_ctx(token)?;
        self.spawn_transfer(id, label, f(ctx));
        Ok(())
    }

    /// Spawn a transfer task and route its failure back as a Command —
    /// the loop is never blocked by transfer IO.
    fn spawn_transfer(
        &self,
        id: &str,
        label: &str,
        fut: impl std::future::Future<Output = Result<()>> + Send + 'static,
    ) {
        let cmd = self.cmd_tx.clone();
        let id = id.to_string();
        let label = label.to_string();
        tokio::spawn(async move {
            let outcome = tokio::spawn(fut).await;
            let err = match outcome {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("{e:#}")),
                Err(join) => Some(format!("transfer task failed to complete: {join}")),
            };
            if let Some(err) = err {
                let _ = cmd.send(Command::TransferFailed { id, label, err });
            }
        });
    }

    fn client(&self) -> Result<&Client> {
        self.client.as_ref().context("not connected")
    }

    fn channel(&self) -> Result<PeerRef> {
        self.peer_cell.lock().unwrap().context("no drive open")
    }

    /// The live drive connection handed to dav/stream/fuse and
    /// transfer contexts — the cells are shared, so callers ride along
    /// on channel switches and vault lock/unlock automatically.
    fn remote(&self) -> Result<Remote> {
        Ok(Remote::new(
            self.client()?.clone(),
            self.peer_cell.clone(),
            self.master_key.clone(),
            self.ns_shared.clone(),
            self.op_pace.clone(),
        ))
    }

    /// Publish the namespace to the UI and the shared DAV snapshot.
    fn push_namespace(&self) {
        *self.ns_shared.lock().unwrap() = self.namespace.clone();
        self.emit(Event::Namespace(self.namespace.clone()));
    }

    fn save_namespace(&self) {
        if self.channel_id == 0 {
            return;
        }
        if let Ok(path) = config::namespace_path(self.channel_id) {
            let _ = config::atomic_json_write(&path, &self.namespace.snapshot());
        }
    }

    async fn send_op(&self, header: &str) -> Result<i64> {
        self.remote()?.send_op(self.channel()?, header).await
    }

    /// Send a control op and fold it into the local namespace.
    async fn send_and_project(&mut self, op: &Op) -> Result<()> {
        let header = wire::format(op);
        let msg_id = self.send_op(&header).await?;
        let mut ns = (*self.namespace).clone();
        if !ns.apply_message(msg_id, &header) {
            anyhow::bail!("op emitted but rejected by projection");
        }
        self.namespace = Arc::new(ns);
        self.save_namespace();
        self.push_namespace();
        Ok(())
    }

    /// Pause suspends the transfer but keeps journal state, unlike cancel
    /// which discards it — the same distinction TDrive makes.
    async fn pause(&mut self, id: &str) -> Result<()> {
        if let Some(TransferTarget::Upload(uuid)) = parse_transfer_id(id) {
            let Some(job) = self
                .journal
                .uploads
                .iter_mut()
                .find(|j| j.upload_uuid == uuid)
            else {
                return self.cancel(id).await;
            };
            job.paused = true;
            self.paused_uploads.insert(id.to_string());
            self.save_journal();
        }
        if let Some(token) = self.cancels.remove(id) {
            // Drop the cancelled token — resume must mint a fresh one or
            // is_cancelled() fires instantly and the job can never resume.
            token.cancel();
        }
        if let Some(TransferTarget::Download(_)) = parse_transfer_id(id) {
            self.paused_downloads.insert(id.to_string());
        }
        self.emit(Event::Transfer(TransferUpdate {
            id: id.to_string(),
            label: String::new(),
            sent: 0,
            total: 0,
            state: TransferState::Paused,
        }));
        Ok(())
    }

    async fn resume(&mut self, id: &str) -> Result<()> {
        match parse_transfer_id(id) {
            Some(TransferTarget::Upload(uuid)) => {
                if !self.paused_uploads.remove(id) {
                    return Err(anyhow!("nothing to resume"));
                }
                let Some(mut job) = self
                    .journal
                    .uploads
                    .iter()
                    .find(|j| j.upload_uuid == uuid)
                    .cloned()
                else {
                    return Err(anyhow!("nothing to resume"));
                };
                if !job.source_identity_matches() {
                    self.paused_uploads.insert(id.to_string());
                    return Err(anyhow!(
                        "upload source changed or is missing — restore it before resuming"
                    ));
                }
                job.paused = false;
                if let Some(stored) = self
                    .journal
                    .uploads
                    .iter_mut()
                    .find(|j| j.upload_uuid == uuid)
                {
                    stored.paused = false;
                }
                self.save_journal();
                let name = job.name.clone();
                let spawned = if job.is_multipart() {
                    self.spawn_cancellable(id, &name, move |ctx| async move {
                        Self::run_upload_task(&ctx, job).await
                    })
                } else {
                    self.spawn_cancellable(id, &name, move |ctx| async move {
                        Self::run_single_upload_task(&ctx, job).await
                    })
                };
                if spawned.is_ok() {
                    if let Ok(Some(batch_id)) =
                        self.upload_queue
                            .mark_file(&uuid, UploadFileState::Active, None)
                    {
                        self.emit_batch_update(&batch_id);
                    }
                }
                spawned
            }
            Some(TransferTarget::Download(file_id)) => {
                if !self.paused_downloads.remove(id) {
                    return Err(anyhow!("nothing to resume"));
                }
                // Reuse the journal row — a fresh DownloadJob would reset
                // confirmed_bytes and re-download from scratch.
                let Some(job) = self
                    .journal
                    .downloads
                    .iter()
                    .find(|j| j.file_id == file_id)
                    .cloned()
                else {
                    return Err(anyhow!("nothing to resume"));
                };
                let name = job.name.clone();
                self.spawn_cancellable(id, &name, move |ctx| async move {
                    Self::run_download_task(&ctx, job).await
                })
            }
            None => Err(anyhow!("nothing to resume")),
        }
    }

    async fn cancel(&mut self, id: &str) -> Result<()> {
        if let Some(token) = self.cancels.get(id) {
            token.cancel();
        }
        if let Some(TransferTarget::Upload(uuid)) = parse_transfer_id(id) {
            if let Some(job) = self.journal.uploads.iter().find(|j| j.upload_uuid == uuid) {
                self.reserved_names
                    .remove(&format!("{}\0{}", job.parent, job.name));
            }
            self.discard_upload_job(&uuid).await?;
            self.paused_uploads.remove(id);
        }
        if let Some(TransferTarget::Download(fid)) = parse_transfer_id(id) {
            let dest = self
                .journal
                .downloads
                .iter()
                .find(|j| j.file_id == fid)
                .map(|j| download::staging_path(&j.dest));
            self.journal.downloads.retain(|j| j.file_id != fid);
            if let Some(staging) = dest {
                let _ = std::fs::remove_file(staging);
            }
            self.save_journal();
        }
        self.cancelled.insert(id.to_string());
        self.emit(Event::Transfer(TransferUpdate {
            id: id.to_string(),
            label: String::new(),
            sent: 0,
            total: 0,
            state: TransferState::Failed,
        }));
        Ok(())
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for ProgressReader<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        match std::pin::Pin::new(&mut self.inner).poll_read(cx, buf) {
            std::task::Poll::Ready(Ok(())) => {
                let got = (buf.filled().len() - before) as u64;
                self.sent += got;
                // Emit at ~10 Hz or every 64 KiB — whichever comes first
                // keeps bars smooth on both fast and slow links.
                if self.sent - self.last_emit >= 64 * 1024
                    || self.last_emit_at.elapsed() >= std::time::Duration::from_millis(100)
                {
                    self.last_emit = self.sent;
                    self.last_emit_at = std::time::Instant::now();
                    (self.on_progress)(self.sent as i64);
                }
                std::task::Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

pub(super) fn media_size(media: &Media) -> usize {
    match media {
        Media::Document(d) => d.size().unwrap_or(0),
        Media::Photo(p) => p.size().unwrap_or(0),
        _ => 0,
    }
}

/// AsyncRead wrapper that reports bytes consumed upstream (throttled).
pub(super) struct ProgressReader<R> {
    inner: R,
    sent: u64,
    last_emit: u64,
    last_emit_at: std::time::Instant,
    on_progress: Box<dyn Fn(i64) + Send + Sync>,
}

impl<R: AsyncRead + Unpin> ProgressReader<R> {
    pub(super) fn new(inner: R, on_progress: impl Fn(i64) + Send + Sync + 'static) -> Self {
        Self {
            inner,
            sent: 0,
            last_emit: 0,
            last_emit_at: std::time::Instant::now(),
            on_progress: Box::new(on_progress),
        }
    }
}

/// `up:`/`dl:` transfer ids — built and parsed only through these.
pub(super) fn upload_transfer_id(key: &str) -> String {
    format!("up:{key}")
}

pub(super) fn download_transfer_id(file_id: &str) -> String {
    format!("dl:{file_id}")
}

enum TransferTarget {
    Upload(String),
    Download(String),
}

fn parse_transfer_id(id: &str) -> Option<TransferTarget> {
    id.strip_prefix("up:")
        .map(|k| TransferTarget::Upload(k.to_string()))
        .or_else(|| {
            id.strip_prefix("dl:")
                .map(|k| TransferTarget::Download(k.to_string()))
        })
}
