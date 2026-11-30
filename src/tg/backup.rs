//! Ledger-driven photo/video backup — discovery, queue scheduling, encrypted
//! staging/upload, receipts, pause and retry. Folder sync remains below and
//! intentionally uses the separate simple transfer journal.
use super::upload::part_attachment_name;
use super::*;
use crate::backup_ledger::{
    BACKUP_MAX_FILE_BYTES, BACKUP_MAX_STAGING_COPIES, BACKUP_STAGING_BUDGET_BYTES, BackupAsset,
    BackupScope, BackupSettings, BackupSource, RECEIPT_SWEEP_BUDGET, ReceiptPresence,
    sanitize_folder_component, sanitize_rel_dir,
};
use crate::backup_scan::scan_media_tree_after;
use sha2::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const STAGING_UNIT_BYTES: i64 = 4096;

fn backup_transfer_id(key: &str) -> String {
    format!("backup:{key}")
}

fn backup_folder_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn next_backup_scan_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn copy_sem() -> Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(BACKUP_MAX_STAGING_COPIES)))
        .clone()
}

fn staging_budget_sem() -> Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEM.get_or_init(|| {
        Arc::new(tokio::sync::Semaphore::new(
            (BACKUP_STAGING_BUDGET_BYTES / STAGING_UNIT_BYTES) as usize,
        ))
    })
    .clone()
}

fn source_id_for_root(root: &std::path::Path) -> String {
    let digest = sha2::Sha256::digest(root.to_string_lossy().as_bytes());
    format!("folder-{}", hex::encode(&digest[..12]))
}

fn stable_upload_uuid(key: &str) -> String {
    let h = key.trim_start_matches("0x");
    if h.len() >= 32 && h.chars().all(|c| c.is_ascii_hexdigit()) {
        return format!(
            "{}-{}-{}-{}-{}",
            &h[0..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..32]
        );
    }
    uuid::Uuid::new_v4().to_string()
}

fn mtime_nanos(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

fn backup_media_kind(name: &str) -> Option<&'static str> {
    if is_image_name(name) {
        Some("photo")
    } else if is_video_name(name) {
        Some("video")
    } else {
        crate::backup_ledger::media_kind_for_name(name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    NotStarted,
    Ordinary,
    Uncertain,
}

#[derive(Debug)]
struct BackupFailure {
    kind: FailureKind,
    message: String,
}

impl BackupFailure {
    fn not_started(message: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::NotStarted,
            message: message.into(),
        }
    }
    fn ordinary(message: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Ordinary,
            message: message.into(),
        }
    }
    fn uncertain(message: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Uncertain,
            message: message.into(),
        }
    }
}

fn short_error(e: impl std::fmt::Display) -> String {
    let mut s = e.to_string();
    if s.len() > 700 {
        s.truncate(700);
    }
    s
}

fn noop_backup_checkpoint() -> crate::remote::CheckpointHook {
    Arc::new(|_| Box::pin(async { Ok(()) }))
}

async fn upload_backup_range(
    ctx: &TransferCtx,
    path: &std::path::Path,
    offset: u64,
    size: u64,
    name: String,
    workers: usize,
    progress: impl Fn(i64) + Send + Sync + 'static,
) -> Result<grammers_client::media::Uploaded> {
    let session = crate::remote::new_upload_session(path, offset, size).await?;
    crate::remote::upload_file_session(
        &ctx.remote.client,
        path,
        offset,
        name,
        workers,
        &session,
        progress,
        noop_backup_checkpoint(),
        Some(ctx.token.clone()),
    )
    .await
}

async fn cancellable_result<F, T>(
    fut: F,
    token: &CancellationToken,
    uncertain: bool,
) -> std::result::Result<T, BackupFailure>
where
    F: std::future::Future<Output = Result<T>>,
{
    tokio::select! {
        res = fut => res.map_err(|e| {
            let msg = short_error(format_args!("{e:#}"));
            if uncertain { BackupFailure::uncertain(msg) } else { BackupFailure::ordinary(msg) }
        }),
        _ = token.cancelled() => {
            if uncertain {
                Err(BackupFailure::uncertain("upload interrupted; remote outcome unknown"))
            } else {
                Err(BackupFailure::not_started("backup paused before the upload was sent"))
            }
        }
    }
}

struct StagedAsset {
    path: PathBuf,
    _copy_permit: tokio::sync::OwnedSemaphorePermit,
    _bytes_permit: tokio::sync::OwnedSemaphorePermit,
}

impl Drop for StagedAsset {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Worker {
    /// Load this drive's ledger and quarantine rows that were in flight when
    /// the previous process died. The file itself is account+drive scoped.
    pub(super) fn load_backup_ledger(&mut self, drive_id: i64) {
        self.backup_active.clear();
        let account_id = config::active_account_id().unwrap_or_else(|_| "default".to_string());
        let scope = BackupScope {
            account_id,
            drive_id,
        };
        let loaded =
            config::photo_backup_path(drive_id).and_then(|path| BackupLedger::open(path, scope));
        match loaded {
            Ok(mut ledger) => {
                if let Err(e) = ledger.recover_interrupted(ops::unix_now()) {
                    self.emit(Event::Error {
                        context: "photo backup",
                        message: format!("ledger recovery: {e:#}"),
                    });
                }
                self.backup_ledger = Some(ledger);
            }
            Err(e) => {
                self.backup_ledger = None;
                self.emit(Event::Error {
                    context: "photo backup",
                    message: format!("ledger: {e:#}"),
                });
            }
        }
        self.emit_backup_status();
    }

    fn backup_blocked_reason(&self) -> Option<String> {
        if self.channel_id == 0 {
            return Some("open a personal drive before starting photo backup".to_string());
        }
        if !self.channel_kind.is_personal() {
            return Some("photo backup requires a personal drive".to_string());
        }
        if self.namespace.encfg.is_none() {
            return Some(
                "photo backup is encrypted-only; enable encryption on this drive".to_string(),
            );
        }
        if self.master_key.lock().unwrap().is_none() {
            return Some("unlock encryption to continue photo backup".to_string());
        }
        None
    }

    pub(super) fn emit_backup_status(&self) {
        let Some(ledger) = self.backup_ledger.as_ref() else {
            return;
        };
        let counts = ledger.status();
        let settings = ledger.settings();
        let mut actionable: Vec<&BackupJob> = ledger
            .jobs()
            .into_iter()
            .filter(|j| {
                matches!(
                    j.status,
                    BackupJobStatus::Uploading
                        | BackupJobStatus::Error
                        | BackupJobStatus::Paused
                        | BackupJobStatus::Missing
                )
            })
            .collect();
        actionable.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.key.cmp(&b.key))
        });
        actionable.truncate(256);
        self.emit(Event::BackupStatus(BackupStatusReport {
            drive_id: self.channel_id,
            enabled: settings.enabled,
            photos: settings.photos,
            videos: settings.videos,
            manual_paused: settings.manual_paused,
            pending: counts.pending,
            uploading: counts.uploading,
            complete: counts.complete,
            error: counts.error,
            paused: counts.paused,
            missing: counts.missing,
            last_error: counts.last_error,
            blocked_reason: self.backup_blocked_reason(),
            device_name: config::backup_device_name().unwrap_or_else(|_| "Device".to_string()),
            destination_parent_id: settings.destination_parent_id.clone(),
            sources: ledger
                .list_sources()
                .into_iter()
                .map(|s| BackupSourceInfo {
                    id: s.id,
                    kind: s.kind,
                    root: s.root,
                    name: s.name,
                    enabled: s.enabled,
                    scan_complete: s.scan_complete,
                })
                .collect(),
            jobs: actionable
                .into_iter()
                .map(|j| BackupJobInfo {
                    key: j.key.clone(),
                    source_id: j.source_id.clone(),
                    asset_id: j.asset_id.clone(),
                    path: j.path.clone(),
                    name: j.name.clone(),
                    media_type: j.media_type.clone(),
                    rel_dir: j.rel_dir.clone(),
                    size: j.size,
                    status: j.status,
                    attempts: j.attempts,
                    next_attempt_at: j.next_attempt_at,
                    last_error: j.last_error.clone(),
                    remote_message_id: j.remote_message_id,
                })
                .collect(),
        }));
    }

    pub(super) async fn backup_configure(
        &mut self,
        enabled: bool,
        photos: bool,
        videos: bool,
        destination_parent: String,
    ) -> Result<()> {
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Err(anyhow!("no backup ledger is loaded"));
        };
        let mut settings = BackupSettings::scoped_default();
        settings.enabled = enabled;
        settings.photos = photos;
        settings.videos = videos;
        settings.destination_parent_id = destination_parent;
        settings.manual_paused = ledger.settings().manual_paused;
        settings.receipt_cursor = ledger.settings().receipt_cursor;
        ledger.put_settings(settings)?;
        self.emit_backup_status();
        self.pump_backup_queue().await
    }

    pub(super) async fn backup_pause(&mut self) -> Result<()> {
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Err(anyhow!("no backup ledger is loaded"));
        };
        ledger.set_manual_paused(true)?;
        for key in self.backup_active.iter().cloned().collect::<Vec<_>>() {
            if let Some(token) = self.cancels.remove(&backup_transfer_id(&key)) {
                token.cancel();
            }
        }
        self.emit_backup_status();
        Ok(())
    }

    pub(super) async fn backup_resume(&mut self) -> Result<()> {
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Err(anyhow!("no backup ledger is loaded"));
        };
        ledger.set_manual_paused(false)?;
        self.emit_backup_status();
        self.pump_backup_queue().await
    }

    pub(super) async fn backup_retry(&mut self, key: Option<String>) -> Result<()> {
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Err(anyhow!("no backup ledger is loaded"));
        };
        if let Some(key) = key {
            ledger.retry_job(&key, ops::unix_now())?;
        } else {
            ledger.retry_errors(ops::unix_now())?;
        }
        self.emit_backup_status();
        self.pump_backup_queue().await
    }

    pub(super) async fn backup_add_source(
        &mut self,
        path: PathBuf,
        name: Option<String>,
    ) -> Result<()> {
        if !path.is_dir() {
            return Err(anyhow!("backup source is not a directory"));
        }
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        let id = source_id_for_root(&canonical);
        self.upsert_backup_source(canonical, id, name, "folder")
            .await
    }

    async fn upsert_backup_source(
        &mut self,
        root: PathBuf,
        id: String,
        name: Option<String>,
        kind: &str,
    ) -> Result<()> {
        let source_name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "Photos".to_string())
        });
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Err(anyhow!("no backup ledger is loaded"));
        };
        ledger.upsert_source(BackupSource {
            id: id.clone(),
            kind: kind.to_string(),
            root: root.clone(),
            name: source_name,
            enabled: true,
            added_at: ops::unix_now(),
            scan_cursor: String::new(),
            scan_complete: false,
        })?;
        self.emit_backup_status();
        if kind == "folder" {
            self.scan_backup_source(&id).await?;
        }
        self.pump_backup_queue().await
    }

    pub(super) async fn backup_remove_source(&mut self, source_id: &str) -> Result<()> {
        let active_keys = self
            .backup_ledger
            .as_ref()
            .map(|ledger| {
                ledger
                    .jobs()
                    .into_iter()
                    .filter(|j| {
                        j.source_id == source_id
                            && j.status == crate::backup_ledger::BackupJobStatus::Uploading
                    })
                    .map(|j| j.key.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for key in active_keys {
            if let Some(token) = self.cancels.remove(&backup_transfer_id(&key)) {
                token.cancel();
            }
        }
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Err(anyhow!("no backup ledger is loaded"));
        };
        ledger.remove_source(source_id)?;
        self.emit_backup_status();
        Ok(())
    }

    /// One-shot picked-file intake. The files are ledger jobs like watched
    /// folder assets, so restart, backoff and dedup semantics are identical.
    pub(super) async fn backup_photos(&mut self, paths: Vec<PathBuf>) -> Result<()> {
        let mut assets = Vec::new();
        let mut first_parent = None;
        for path in paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "media".into());
            let Some(media_type) = backup_media_kind(&name) else {
                continue;
            };
            if !path.is_file() {
                continue;
            }
            let meta = std::fs::metadata(&path)?;
            let modified = mtime_nanos(&meta);
            let size = meta.len() as i64;
            if first_parent.is_none() {
                first_parent = path.parent().map(|p| p.to_path_buf());
            }
            let id = path.to_string_lossy().replace('\\', "/");
            assets.push(BackupAsset {
                asset_id: id,
                version: format!("{modified}:{size}"),
                path: path.clone(),
                name: name.clone(),
                media_type: media_type.to_string(),
                resource_id: String::new(),
                modified_at: modified,
                captured_at: 0,
                rel_dir: String::new(),
                size,
            });
        }
        if assets.is_empty() {
            return Err(anyhow!("no photo or video files selected"));
        }
        let root = first_parent.context("picked files have no parent directory")?;
        let id = format!("picked-{}", &source_id_for_root(&root)[..20]);
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Err(anyhow!("no backup ledger is loaded"));
        };
        if ledger.source(&id).is_none() {
            ledger.upsert_source(BackupSource {
                id: id.clone(),
                kind: "picked".into(),
                root: root.clone(),
                name: "Selected media".into(),
                enabled: true,
                added_at: ops::unix_now(),
                scan_cursor: String::new(),
                scan_complete: true,
            })?;
        }
        for page in assets.chunks(crate::backup_ledger::DEFAULT_PAGE_SIZE) {
            ledger.enqueue_assets(&id, page, ops::unix_now())?;
        }
        self.emit_backup_status();
        self.pump_backup_queue().await
    }

    /// Reconcile receipts, rediscover watched folders, then fill both backup
    /// worker slots. Receipt reconciliation is projection-local — no Telegram
    /// probe per receipt.
    pub(super) async fn backup_tick(&mut self) -> Result<()> {
        if self.backup_ledger.is_none() {
            return Ok(());
        }
        self.reconcile_backup_receipts()?;
        let sources = self
            .backup_ledger
            .as_ref()
            .map(|l| l.list_sources())
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.enabled && s.kind == "folder")
            .map(|s| s.id)
            .collect::<Vec<_>>();
        for id in sources {
            self.scan_backup_source(&id).await?;
        }
        self.pump_backup_queue().await
    }

    fn reconcile_backup_receipts(&mut self) -> Result<()> {
        let ns = self.namespace.clone();
        let frontier = ns.last_msg_id;
        let Some(ledger) = self.backup_ledger.as_mut() else {
            return Ok(());
        };
        let sweep = ledger.reconcile_receipts(
            |msg_id| {
                if msg_id > frontier {
                    return ReceiptPresence::Unknown;
                }
                let file_id = wire::file_obj_id(msg_id);
                match ns.files.get(&file_id) {
                    Some(f) if !f.tombstoned => ReceiptPresence::Present,
                    _ => ReceiptPresence::Gone,
                }
            },
            RECEIPT_SWEEP_BUDGET,
            ops::unix_now(),
        )?;
        if sweep.gone > 0 || sweep.restored > 0 {
            self.emit_backup_status();
        }
        Ok(())
    }

    /// Start one background watched-source scan. The blocking walker emits
    /// bounded pages back onto the command queue, so large libraries neither
    /// block pause/retry/status commands nor materialize in memory. A complete
    /// scan starts over; an interrupted scan resumes after its durable cursor.
    async fn scan_backup_source(&mut self, source_id: &str) -> Result<()> {
        let Some(source) = self
            .backup_ledger
            .as_ref()
            .and_then(|l| l.source(source_id))
            .cloned()
        else {
            return Ok(());
        };
        if !source.enabled
            || source.root.as_os_str().is_empty()
            || self.backup_scanning.contains_key(source_id)
        {
            return Ok(());
        }
        if source.scan_complete {
            if let Some(ledger) = self.backup_ledger.as_mut() {
                ledger.reset_discovery(source_id)?;
            }
        }
        let resume_after = self
            .backup_ledger
            .as_ref()
            .and_then(|l| l.source(source_id))
            .map(|s| s.scan_cursor.clone())
            .unwrap_or_default();
        let scan_id = next_backup_scan_id();
        self.backup_scanning.insert(source_id.to_string(), scan_id);
        let drive_id = self.channel_id;
        let source_id_owned = source_id.to_string();
        let scan_cmd = self.cmd_tx.clone();
        let finish_cmd = self.cmd_tx.clone();
        let page_slots = Arc::new(tokio::sync::Semaphore::new(2));
        let root = source.root.clone();
        let mut excluded = Vec::new();
        if let Ok(staging) = config::staging_dir() {
            excluded.push(staging);
        }
        if let Ok(ledger_path) = config::photo_backup_path(self.channel_id) {
            if let Some(parent) = ledger_path.parent() {
                excluded.push(parent.to_path_buf());
            }
        }
        tokio::spawn(async move {
            let scan_source = source_id_owned.clone();
            let join = tokio::task::spawn_blocking(move || {
                let mut expected_cursor = resume_after.clone();
                scan_media_tree_after(
                    &root,
                    &excluded,
                    crate::backup_ledger::DEFAULT_PAGE_SIZE,
                    &resume_after,
                    |page| {
                        let Some(next) = page.last().map(|a| a.asset_id.clone()) else {
                            return Ok(());
                        };
                        let scan_permit = page_slots
                            .clone()
                            .blocking_acquire_owned()
                            .map_err(|_| anyhow!("backup scan queue closed"))?;
                        scan_cmd
                            .send(Command::BackupScanPage {
                                drive_id,
                                source_id: scan_source.clone(),
                                scan_id,
                                expected_cursor: expected_cursor.clone(),
                                assets: page,
                                scan_permit,
                            })
                            .map_err(|_| anyhow!("backup scan consumer stopped"))?;
                        expected_cursor = next;
                        Ok(())
                    },
                )
            })
            .await;
            let error = match join {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(short_error(format_args!("{e:#}"))),
                Err(e) => Some(format!("backup scan task failed: {e}")),
            };
            let _ = finish_cmd.send(Command::BackupScanFinished {
                drive_id,
                source_id: source_id_owned,
                scan_id,
                error,
            });
        });
        Ok(())
    }

    pub(super) async fn backup_scan_page(
        &mut self,
        drive_id: i64,
        source_id: String,
        scan_id: u64,
        expected_cursor: String,
        assets: Vec<BackupAsset>,
        _scan_permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<()> {
        if drive_id != self.channel_id
            || self.backup_scanning.get(&source_id) != Some(&scan_id)
            || assets.is_empty()
        {
            return Ok(());
        }
        let Some(next) = assets.last().map(|a| a.asset_id.clone()) else {
            return Ok(());
        };
        let committed = if let Some(ledger) = self.backup_ledger.as_mut() {
            ledger
                .enqueue_assets(&source_id, &assets, ops::unix_now())
                .and_then(|_| {
                    ledger.commit_scan_checkpoint(&source_id, &expected_cursor, &next, false)
                })
        } else {
            return Ok(());
        };
        if let Err(e) = committed {
            // A reset/re-added source owns a new cursor stream. Stop accepting
            // this stale scan; the next tick starts a fresh one.
            self.backup_scanning.remove(&source_id);
            return Err(e);
        }
        self.emit_backup_status();
        self.pump_backup_queue().await
    }

    pub(super) async fn backup_scan_finished(
        &mut self,
        drive_id: i64,
        source_id: String,
        scan_id: u64,
        error: Option<String>,
    ) -> Result<()> {
        if drive_id != self.channel_id || self.backup_scanning.get(&source_id) != Some(&scan_id) {
            return Ok(());
        }
        self.backup_scanning.remove(&source_id);
        if let Some(error) = error {
            if !error.is_empty() {
                self.emit(Event::Error {
                    context: "photo backup scan",
                    message: error,
                });
            }
        } else if let Some(ledger) = self.backup_ledger.as_mut() {
            if ledger.source(&source_id).is_some() {
                let expected = ledger
                    .source(&source_id)
                    .map(|s| s.scan_cursor.clone())
                    .unwrap_or_default();
                ledger.commit_scan_checkpoint(&source_id, &expected, "", true)?;
            }
        }
        self.emit_backup_status();
        self.pump_backup_queue().await
    }

    /// Fill at most two backup upload slots. Every claim is durable before the
    /// task starts; outcomes return through BackupJobOutcome so retry state is
    /// owned by the command loop.
    pub(super) async fn pump_backup_queue(&mut self) -> Result<()> {
        if self.backup_ledger.is_none() {
            return Ok(());
        }
        if let Some(reason) = self.backup_blocked_reason() {
            // Waiting is a visible queue state, never a plaintext fallback.
            if self
                .backup_ledger
                .as_ref()
                .map(|l| l.status().total())
                .unwrap_or(0)
                > 0
            {
                self.emit(Event::Status { message: reason });
            }
            self.emit_backup_status();
            return Ok(());
        }
        while self.backup_active.len() < BACKUP_MAX_STAGING_COPIES {
            let now = ops::unix_now();
            let claimed = {
                let Some(ledger) = self.backup_ledger.as_mut() else {
                    return Ok(());
                };
                ledger.claim_next(now)?
            };
            let Some(job) = claimed else { break };
            let (destination, device, source_name) = {
                let ledger = self.backup_ledger.as_ref().unwrap();
                (
                    ledger.settings().destination_parent_id.clone(),
                    config::backup_device_name().unwrap_or_else(|_| "Device".into()),
                    ledger
                        .source(&job.source_id)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| "Photos".into()),
                )
            };
            let key = job.key.clone();
            let transfer_id = backup_transfer_id(&key);
            let label = job.name.clone();
            self.backup_active.insert(key.clone());
            let spawn = self.spawn_cancellable(&transfer_id, &label, move |ctx| async move {
                Self::run_backup_upload_task(&ctx, job, destination, device, source_name).await
            });
            if let Err(e) = spawn {
                self.backup_active.remove(&key);
                if let Some(ledger) = self.backup_ledger.as_mut() {
                    let _ =
                        ledger.fail_job(&key, &short_error(format_args!("{e:#}")), ops::unix_now());
                }
            }
        }
        self.emit_backup_status();
        Ok(())
    }

    pub(super) async fn backup_job_outcome(
        &mut self,
        drive_id: i64,
        key: String,
        outcome: BackupUploadOutcome,
    ) -> Result<()> {
        if drive_id != self.channel_id {
            return Ok(());
        }
        self.backup_active.remove(&key);
        self.cancels.remove(&backup_transfer_id(&key));
        let now = ops::unix_now();
        if let Some(ledger) = self.backup_ledger.as_mut() {
            // A removed source drops unfinished rows immediately; its already-
            // cancelled in-flight task can still report an outcome afterwards.
            if ledger.job(&key).is_some() {
                match outcome {
                    BackupUploadOutcome::Complete { message_id } => {
                        ledger.complete_job(&key, message_id, now)?
                    }
                    BackupUploadOutcome::NotStarted => ledger.defer_job(&key, now)?,
                    BackupUploadOutcome::Failed { error } => {
                        ledger.fail_job(&key, &error, now)?;
                    }
                    BackupUploadOutcome::Uncertain { error } => {
                        ledger.hold_uncertain_job(&key, &error, now)?
                    }
                }
            }
        }
        self.emit_backup_status();
        self.pump_backup_queue().await
    }

    async fn run_backup_upload_task(
        ctx: &TransferCtx,
        job: BackupJob,
        destination_root: String,
        device_name: String,
        source_name: String,
    ) -> Result<()> {
        let transfer_id = backup_transfer_id(&job.key);
        ctx.update(&transfer_id, &job.name, 0, job.size, TransferState::Active);
        let result =
            Self::backup_upload_inner(ctx, &job, &destination_root, &device_name, &source_name)
                .await;
        let (outcome, state) = match result {
            Ok(message_id) => (
                BackupUploadOutcome::Complete { message_id },
                TransferState::Done,
            ),
            Err(e) => {
                let outcome = match e.kind {
                    FailureKind::NotStarted => BackupUploadOutcome::NotStarted,
                    FailureKind::Ordinary => BackupUploadOutcome::Failed { error: e.message },
                    FailureKind::Uncertain => BackupUploadOutcome::Uncertain { error: e.message },
                };
                let state = if matches!(outcome, BackupUploadOutcome::Failed { .. }) {
                    TransferState::Failed
                } else {
                    TransferState::Paused
                };
                (outcome, state)
            }
        };
        ctx.journal(Command::BackupJobOutcome {
            drive_id: ctx.peer.id.bare_id_unchecked(),
            key: job.key.clone(),
            outcome,
        });
        let total = job.size.max(0);
        let sent = if state == TransferState::Done {
            total
        } else {
            0
        };
        ctx.update(&transfer_id, &job.name, sent, total, state);
        Ok(())
    }

    async fn backup_upload_inner(
        ctx: &TransferCtx,
        job: &BackupJob,
        destination_root: &str,
        device_name: &str,
        source_name: &str,
    ) -> std::result::Result<i64, BackupFailure> {
        if job.size > BACKUP_MAX_FILE_BYTES {
            return Err(BackupFailure::ordinary(
                crate::backup_ledger::OVERSIZE_REASON,
            ));
        }
        if ctx.token.is_cancelled() {
            return Err(BackupFailure::not_started("backup paused before upload"));
        }
        let parent =
            Self::ensure_backup_folder(ctx, job, destination_root, device_name, source_name)
                .await?;
        let staged = Self::stage_backup_asset(ctx, job).await?;
        let result = Self::upload_staged_backup(ctx, job, &staged.path, &parent).await;
        drop(staged);
        result
    }

    /// Resolve/create `Photo backup / <device> / <source> / <relative dirs>`.
    /// Folder ids are deterministic per chain, so a retried uncertain mkdir
    /// cannot multiply the layout; namespace first-mkdir-wins completes the
    /// idempotency story.
    async fn ensure_backup_folder(
        ctx: &TransferCtx,
        job: &BackupJob,
        destination_root: &str,
        device_name: &str,
        source_name: &str,
    ) -> std::result::Result<String, BackupFailure> {
        // Two backup workers often need the same freshly-minted parent chain.
        // Serialize layout resolution locally so they cannot both pass the
        // namespace check before either mkdir op lands.
        let _folder_guard = backup_folder_lock().lock().await;
        let mut chain = vec![
            "Photo backup".to_string(),
            sanitize_folder_component(device_name),
            sanitize_folder_component(source_name),
        ];
        chain.extend(sanitize_rel_dir(&job.rel_dir));
        let mut parent = destination_root.to_string();
        let mut creating = false;
        for name in chain {
            let existing = if creating {
                None
            } else {
                ctx.remote
                    .namespace()
                    .folders
                    .values()
                    .find(|d| d.parent == parent && d.name == name && !d.tombstoned)
                    .map(|d| d.id.clone())
            };
            if let Some(id) = existing {
                parent = id;
                continue;
            }
            creating = true;
            let digest = sha2::Sha256::digest(
                format!("tdrive.backup.folder\0{}\0{}", parent, name).as_bytes(),
            );
            let id = format!("d:pb{}", hex::encode(&digest[..16]));
            let op = ops::mkdir_with_id(id.clone(), parent.clone(), name);
            let header = wire::format(&op);
            let msg_id = cancellable_result(ctx.send_op(&header), &ctx.token, true).await?;
            if msg_id <= 0 {
                return Err(BackupFailure::uncertain(
                    "folder operation send outcome unknown",
                ));
            }
            ctx.op_applied(header, msg_id);
            parent = id;
        }
        Ok(parent)
    }

    /// Copy the source into private staging while checking its size+mtime
    /// version before and after the copy. Two copy slots and a byte-unit
    /// semaphore enforce the 2-copy / aggregate-4-GiB staging bound.
    async fn stage_backup_asset(
        ctx: &TransferCtx,
        job: &BackupJob,
    ) -> std::result::Result<StagedAsset, BackupFailure> {
        let copy_permit = copy_sem()
            .acquire_owned()
            .await
            .map_err(|_| BackupFailure::ordinary("backup staging queue closed"))?;
        let units = ((job.size.max(1) + STAGING_UNIT_BYTES - 1) / STAGING_UNIT_BYTES) as u32;
        let bytes_permit = staging_budget_sem()
            .acquire_many_owned(units)
            .await
            .map_err(|_| BackupFailure::ordinary("backup staging budget closed"))?;
        if ctx.token.is_cancelled() {
            return Err(BackupFailure::not_started("backup paused before staging"));
        }
        let dir = config::staging_dir()
            .unwrap_or_else(|_| std::env::temp_dir())
            .join("photo-backup");
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| BackupFailure::ordinary(short_error(e)))?;
        let ext = std::path::Path::new(&job.name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("bin");
        let dest = dir.join(format!("{}.{ext}", job.key));
        copy_snapshot(job, &dest, &ctx.token).await?;
        Ok(StagedAsset {
            path: dest,
            _copy_permit: copy_permit,
            _bytes_permit: bytes_permit,
        })
    }

    /// Upload the immutable staged snapshot through the encrypted path. Sends
    /// are classified at exact boundaries: byte-upload/preparation failures are
    /// ordinary, while any Telegram object send without a positive receipt is
    /// uncertain and requires explicit retry.
    async fn upload_staged_backup(
        ctx: &TransferCtx,
        job: &BackupJob,
        staged: &PathBuf,
        parent: &str,
    ) -> std::result::Result<i64, BackupFailure> {
        let master = ctx
            .remote
            .master_key()
            .ok_or_else(|| BackupFailure::not_started("drive locked before backup upload"))?;
        let ct_path = config::staging_dir()
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(format!("tdrive-backup-enc-{}.bin", job.key));
        let header = crypto::new_tde1_header(job.size as u64)
            .map_err(|e| BackupFailure::ordinary(short_error(format_args!("{e:#}"))))?;
        let pt = staged.clone();
        let ct = ct_path.clone();
        let encrypted_len = tokio::task::spawn_blocking(move || {
            crypto::encrypt_file_with_header(&master, &pt, &ct, &header)
        })
        .await
        .map_err(|e| BackupFailure::ordinary(short_error(e)))?
        .map_err(|e| BackupFailure::ordinary(short_error(format_args!("{e:#}"))))? as i64;
        let cleanup = |ct_path: &PathBuf| {
            let _ = std::fs::remove_file(ct_path);
        };
        let upload_uuid = stable_upload_uuid(&job.key);
        if encrypted_len <= MAX_PART_BYTES {
            let transfer_id = backup_transfer_id(&job.key);
            let label = job.name.clone();
            let total = job.size;
            let tx = ctx.tx.clone();
            let uploaded = cancellable_result(
                upload_backup_range(
                    ctx,
                    &ct_path,
                    0,
                    encrypted_len as u64,
                    job.name.clone(),
                    4,
                    move |sent| {
                        let _ = tx.try_send(Event::Transfer(TransferUpdate {
                            id: transfer_id.clone(),
                            label: label.clone(),
                            sent,
                            total,
                            state: TransferState::Active,
                        }));
                    },
                ),
                &ctx.token,
                false,
            )
            .await;
            let uploaded = match uploaded {
                Ok(u) => u,
                Err(e) => {
                    cleanup(&ct_path);
                    return Err(e);
                }
            };
            let caption = wire::format(&ops::file_upload(
                parent.to_string(),
                job.name.clone(),
                encrypted_len,
                true,
                job.size,
                upload_uuid.clone(),
            ));
            let sent = cancellable_result(
                ctx.remote.send_doc_op(ctx.peer, uploaded, &caption),
                &ctx.token,
                true,
            )
            .await;
            let msg_id = match sent {
                Ok(id) if id > 0 => id,
                Ok(_) => {
                    cleanup(&ct_path);
                    return Err(BackupFailure::uncertain("send outcome unknown"));
                }
                Err(e) => {
                    cleanup(&ct_path);
                    return Err(e);
                }
            };
            ctx.op_applied(caption, msg_id);
            Self::publish_renditions(ctx, staged, &job.name, msg_id, msg_id, "", true).await;
            cleanup(&ct_path);
            return Ok(msg_id);
        }

        let part_count = ((encrypted_len + MAX_PART_BYTES - 1) / MAX_PART_BYTES) as i32;
        let mut send_started = false;
        for index in 0..part_count {
            let offset = index as i64 * MAX_PART_BYTES;
            let size = (encrypted_len - offset).min(MAX_PART_BYTES);
            let transfer_id = backup_transfer_id(&job.key);
            let label = job.name.clone();
            let tx = ctx.tx.clone();
            let total = job.size;
            let base = offset.min(job.size);
            let uploaded = cancellable_result(
                upload_backup_range(
                    ctx,
                    &ct_path,
                    offset as u64,
                    size as u64,
                    part_attachment_name(&job.name, index, part_count),
                    4,
                    move |sent| {
                        let _ = tx.try_send(Event::Transfer(TransferUpdate {
                            id: transfer_id.clone(),
                            label: label.clone(),
                            sent: base + sent,
                            total,
                            state: TransferState::Active,
                        }));
                    },
                ),
                &ctx.token,
                send_started,
            )
            .await;
            let uploaded = match uploaded {
                Ok(u) => u,
                Err(e) => {
                    cleanup(&ct_path);
                    return Err(e);
                }
            };
            let caption = wire::format(&ops::file_part(upload_uuid.clone(), index, size));
            let part_msg_id = match cancellable_result(
                ctx.remote.send_doc_op(ctx.peer, uploaded, &caption),
                &ctx.token,
                true,
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    cleanup(&ct_path);
                    return Err(e);
                }
            };
            if part_msg_id <= 0 {
                cleanup(&ct_path);
                return Err(BackupFailure::uncertain("part send outcome unknown"));
            }
            send_started = true;
        }
        let manifest = ops::file_manifest(
            upload_uuid.clone(),
            parent.to_string(),
            job.name.clone(),
            part_count,
            encrypted_len,
            job.created_at,
            true,
            job.size,
        );
        let header = wire::format(&manifest);
        let msg_id = match cancellable_result(ctx.send_op(&header), &ctx.token, true).await {
            Ok(id) if id > 0 => id,
            Ok(_) => {
                cleanup(&ct_path);
                return Err(BackupFailure::uncertain("manifest send outcome unknown"));
            }
            Err(e) => {
                cleanup(&ct_path);
                return Err(e);
            }
        };
        ctx.op_applied(header, msg_id);
        Self::publish_renditions(ctx, staged, &job.name, msg_id, 0, &upload_uuid, true).await;
        cleanup(&ct_path);
        Ok(msg_id)
    }

    /// Register a local↔remote sync pair and upload whatever's new
    /// right away — dedupes on the local path.
    pub(super) async fn add_sync_pair(&mut self, local: PathBuf, remote: String) -> Result<()> {
        if !self
            .journal
            .sync_pairs
            .iter()
            .any(|p| p.local == local && p.remote == remote)
        {
            self.journal.sync_pairs.push(crate::journal::SyncPair {
                local: local.clone(),
                remote: remote.clone(),
            });
            self.save_journal();
        }
        let paths: Vec<PathBuf> = std::fs::read_dir(&local)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect()
            })
            .unwrap_or_default();
        for path in paths {
            let key = path.to_string_lossy().to_string();
            if self.journal.backup_seen.contains(&key) {
                continue;
            }
            if let Err(e) = self.upload(path.clone(), remote.clone()).await {
                self.emit(Event::Error {
                    context: "folder sync",
                    message: format!("{}: {e:#}", path.display()),
                });
            } else {
                self.journal.backup_seen.insert(key);
                self.save_journal();
            }
        }
        Ok(())
    }

    /// Tick every registered sync pair — uploads files that appeared
    /// since the last pass (ledger-driven, so restarts are safe).
    pub(super) async fn sync_tick(&mut self) -> Result<()> {
        let pairs = self.journal.sync_pairs.clone();
        for pair in pairs {
            // A deleted remote folder just errors its uploads — the
            // pair stays so a restored folder resumes syncing.
            self.add_sync_pair(pair.local, pair.remote).await?;
        }
        Ok(())
    }
}

async fn copy_snapshot(
    job: &BackupJob,
    dest: &PathBuf,
    token: &CancellationToken,
) -> std::result::Result<(), BackupFailure> {
    let before =
        std::fs::metadata(&job.path).map_err(|e| BackupFailure::ordinary(short_error(e)))?;
    if before.len() as i64 != job.size {
        return Err(BackupFailure::ordinary(
            "source file changed size before staging",
        ));
    }
    let before_mtime = mtime_nanos(&before);
    let mut input = tokio::fs::File::open(&job.path)
        .await
        .map_err(|e| BackupFailure::ordinary(short_error(e)))?;
    let mut output = tokio::fs::File::create(dest)
        .await
        .map_err(|e| BackupFailure::ordinary(short_error(e)))?;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if token.is_cancelled() {
            let _ = std::fs::remove_file(dest);
            return Err(BackupFailure::not_started("backup paused during staging"));
        }
        let n = input
            .read(&mut buf)
            .await
            .map_err(|e| BackupFailure::ordinary(short_error(e)))?;
        if n == 0 {
            break;
        }
        output
            .write_all(&buf[..n])
            .await
            .map_err(|e| BackupFailure::ordinary(short_error(e)))?;
    }
    output
        .flush()
        .await
        .map_err(|e| BackupFailure::ordinary(short_error(e)))?;
    drop(output);
    drop(input);
    let after =
        std::fs::metadata(&job.path).map_err(|e| BackupFailure::ordinary(short_error(e)))?;
    if after.len() != before.len() || mtime_nanos(&after) != before_mtime {
        let _ = std::fs::remove_file(dest);
        return Err(BackupFailure::ordinary(
            "source file changed while it was being staged",
        ));
    }
    Ok(())
}
