//! Durable photo/video backup ledger.
//!
//! The ledger is deliberately independent from the transfer journal and the
//! namespace projection: it records selected sources, discovered asset
//! versions, queue state, scan checkpoints, pause state, backoff and positive
//! remote receipts. Its on-disk format is newline-delimited JSON. Mutations are
//! appended first and then applied in memory; a torn final line is ignored on
//! recovery, and the log is compacted atomically once it grows.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_PAGE_SIZE: usize = 128;
pub const DEFAULT_MAX_ATTEMPTS: u32 = 8;
pub const DEFAULT_BASE_BACKOFF_SECS: i64 = 60;
pub const RECEIPT_BATCH: usize = 256;
pub const RECEIPT_SWEEP_BUDGET: usize = 2048;
pub const BACKUP_MAX_FILE_BYTES: i64 = 4 * 1024 * 1024 * 1024;
pub const BACKUP_STAGING_BUDGET_BYTES: i64 = 4 * 1024 * 1024 * 1024;
pub const BACKUP_MAX_STAGING_COPIES: usize = 2;
pub const RECEIPT_MISSING_REASON: &str =
    "Backed-up file is no longer in the drive. Retry to upload it again.";
pub const OVERSIZE_REASON: &str = "File exceeds the 4 GiB photo backup limit.";

const LEDGER_FORMAT_VERSION: u32 = 1;
const COMPACT_AFTER_EVENTS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupScope {
    pub account_id: String,
    pub drive_id: i64,
}

impl BackupScope {
    pub fn valid(&self) -> bool {
        !self.account_id.is_empty() && self.drive_id > 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSettings {
    pub enabled: bool,
    pub photos: bool,
    pub videos: bool,
    pub manual_paused: bool,
    pub destination_parent_id: String,
    /// Kept for parity with upstream settings. Current backup uploads are
    /// encrypted-only, so writers always force this to true.
    pub encrypt: bool,
    #[serde(default)]
    pub receipt_cursor: i64,
}

impl BackupSettings {
    pub fn scoped_default() -> Self {
        Self {
            enabled: true,
            photos: true,
            videos: true,
            manual_paused: false,
            destination_parent_id: String::new(),
            encrypt: true,
            receipt_cursor: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSource {
    pub id: String,
    pub kind: String,
    pub root: PathBuf,
    pub name: String,
    pub enabled: bool,
    pub added_at: i64,
    #[serde(default)]
    pub scan_cursor: String,
    #[serde(default)]
    pub scan_complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupAsset {
    pub asset_id: String,
    pub version: String,
    pub path: PathBuf,
    pub name: String,
    pub media_type: String,
    #[serde(default)]
    pub resource_id: String,
    #[serde(default)]
    pub modified_at: i64,
    #[serde(default)]
    pub captured_at: i64,
    #[serde(default)]
    pub rel_dir: String,
    pub size: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupJobStatus {
    Pending,
    Uploading,
    Complete,
    Error,
    Paused,
    Missing,
}

impl BackupJobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Uploading => "uploading",
            Self::Complete => "complete",
            Self::Error => "error",
            Self::Paused => "paused",
            Self::Missing => "missing",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupJob {
    pub key: String,
    pub source_id: String,
    pub asset_id: String,
    pub version: String,
    pub path: PathBuf,
    pub name: String,
    pub media_type: String,
    #[serde(default)]
    pub resource_id: String,
    #[serde(default)]
    pub modified_at: i64,
    #[serde(default)]
    pub captured_at: i64,
    #[serde(default)]
    pub rel_dir: String,
    pub size: i64,
    pub status: BackupJobStatus,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub next_attempt_at: i64,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub remote_message_id: i64,
    #[serde(default)]
    pub remote_file_id: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupStatusCounts {
    pub pending: i64,
    pub uploading: i64,
    pub complete: i64,
    pub error: i64,
    pub paused: i64,
    pub missing: i64,
    pub last_error: String,
}

impl BackupStatusCounts {
    pub fn total(&self) -> i64 {
        self.pending + self.uploading + self.complete + self.error + self.paused + self.missing
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptPresence {
    /// The projected file exists and is neither missing nor tombstoned.
    Present,
    /// The projected file is absent or trashed. Backup deliberately treats
    /// trash as unavailable because this port exposes purge/restore through a
    /// separate user flow; reconciliation must not count it as backed up.
    Gone,
    /// The local projection has not caught up far enough to decide.
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReceiptSweep {
    pub examined: usize,
    pub gone: usize,
    pub restored: usize,
    pub complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum LedgerEvent {
    Header { version: u32, scope: BackupScope },
    Settings { settings: BackupSettings },
    Source { source: BackupSource },
    SourceRemoved { source_id: String },
    Job { job: BackupJob },
    JobRemoved { key: String },
}

/// Durable ledger for one account+drive. The path normally lives in the
/// per-account data directory and includes the drive id, so scope confusion is
/// doubly impossible; the header is still validated on every open.
pub struct BackupLedger {
    path: PathBuf,
    scope: BackupScope,
    settings: BackupSettings,
    sources: BTreeMap<String, BackupSource>,
    jobs: BTreeMap<String, BackupJob>,
    events_since_compact: usize,
}

impl BackupLedger {
    pub fn open(path: impl AsRef<Path>, scope: BackupScope) -> Result<Self> {
        if !scope.valid() {
            bail!("backup ledger scope is invalid");
        }
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut ledger = Self {
            path: path.clone(),
            scope: scope.clone(),
            settings: BackupSettings::scoped_default(),
            sources: BTreeMap::new(),
            jobs: BTreeMap::new(),
            events_since_compact: 0,
        };
        if !path.exists() {
            ledger.append_events(&[LedgerEvent::Header {
                version: LEDGER_FORMAT_VERSION,
                scope,
            }])?;
            return Ok(ledger);
        }
        let raw = std::fs::read_to_string(&path)?;
        let mut saw_header = false;
        let lines: Vec<&str> = raw.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let event: LedgerEvent = match serde_json::from_str(line) {
                Ok(e) => e,
                Err(_) if idx + 1 == lines.len() => {
                    // Appends are write+fsync batches, but power loss can still
                    // leave a torn tail. Discarding only that tail preserves every
                    // complete preceding record.
                    break;
                }
                Err(e) => {
                    return Err(anyhow!(
                        "backup ledger {} is corrupt at line {}: {e}",
                        path.display(),
                        idx + 1
                    ));
                }
            };
            if let LedgerEvent::Header {
                version,
                scope: stored,
            } = &event
            {
                if *version != LEDGER_FORMAT_VERSION {
                    bail!("unsupported backup ledger version {version}");
                }
                if *stored != ledger.scope {
                    bail!("backup ledger scope mismatch");
                }
                saw_header = true;
                continue;
            }
            ledger.apply_event(event);
        }
        if !saw_header && !lines.is_empty() {
            bail!("backup ledger has no header");
        }
        Ok(ledger)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn scope(&self) -> &BackupScope {
        &self.scope
    }

    pub fn settings(&self) -> &BackupSettings {
        &self.settings
    }

    pub fn put_settings(&mut self, mut settings: BackupSettings) -> Result<()> {
        // Encrypted-only is a hard product invariant. Older or malicious
        // settings cannot flip backup into plaintext upload.
        settings.encrypt = true;
        self.commit_events(vec![LedgerEvent::Settings { settings }])
    }

    pub fn set_manual_paused(&mut self, paused: bool) -> Result<()> {
        let mut settings = self.settings.clone();
        settings.manual_paused = paused;
        self.put_settings(settings)
    }

    pub fn upsert_source(&mut self, mut source: BackupSource) -> Result<()> {
        if source.id.is_empty() || source.kind.is_empty() || source.root.as_os_str().is_empty() {
            bail!("backup source is invalid");
        }
        if source.name.is_empty() {
            source.name = source
                .root
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| source.id.clone());
        }
        if self.sources.len() >= 256 && !self.sources.contains_key(&source.id) {
            bail!("backup source limit reached");
        }
        for other in self.sources.values() {
            if other.id != source.id && paths_overlap(&other.root, &source.root) {
                bail!(
                    "backup source {} overlaps existing source {}",
                    source.root.display(),
                    other.root.display()
                );
            }
        }
        if source.added_at == 0 {
            source.added_at = unix_now();
        }
        if let Some(old) = self.sources.get(&source.id) {
            if old.root != source.root || old.kind != source.kind {
                source.scan_cursor.clear();
                source.scan_complete = false;
            } else {
                source.scan_cursor = old.scan_cursor.clone();
                source.scan_complete = old.scan_complete;
            }
        }
        self.commit_events(vec![LedgerEvent::Source { source }])
    }

    /// Remove a source and all unfinished work it owned. Complete receipts are
    /// retained: they remain both the dedup record and the historical proof
    /// that bytes reached the drive. Nothing in the cloud is touched.
    pub fn remove_source(&mut self, source_id: &str) -> Result<()> {
        if self
            .jobs
            .values()
            .any(|j| j.source_id == source_id && j.status == BackupJobStatus::Uploading)
        {
            bail!("backup source has an active upload");
        }
        if !self.sources.contains_key(source_id) {
            return Ok(());
        }
        self.commit_events(vec![LedgerEvent::SourceRemoved {
            source_id: source_id.to_string(),
        }])
    }

    pub fn list_sources(&self) -> Vec<BackupSource> {
        self.sources.values().cloned().collect()
    }

    pub fn source(&self, source_id: &str) -> Option<&BackupSource> {
        self.sources.get(source_id)
    }

    pub fn reset_discovery(&mut self, source_id: &str) -> Result<()> {
        let Some(mut source) = self.sources.get(source_id).cloned() else {
            return Ok(());
        };
        source.scan_cursor.clear();
        source.scan_complete = false;
        self.commit_events(vec![LedgerEvent::Source { source }])
    }

    /// Enqueue a bounded discovery page. Asset identity is the scoped source +
    /// asset id + version + resource id; for desktop assets that id is the
    /// relative path and the version is size+mtime, so the same file version is
    /// never queued twice. A newer version supersedes unfinished older rows,
    /// while older complete receipts remain as receipts.
    pub fn enqueue_assets(
        &mut self,
        source_id: &str,
        assets: &[BackupAsset],
        now: i64,
    ) -> Result<usize> {
        if assets.len() > DEFAULT_PAGE_SIZE {
            bail!("backup scan page exceeds {DEFAULT_PAGE_SIZE} assets");
        }
        if !self.sources.contains_key(source_id) {
            bail!("backup source not found");
        }
        let settings = self.settings.clone();
        let mut events = Vec::new();
        let mut added = 0usize;

        for asset in assets {
            if asset.asset_id.is_empty()
                || asset.version.is_empty()
                || asset.path.as_os_str().is_empty()
                || !media_allowed(asset, &settings)
            {
                continue;
            }
            let key = job_key(&self.scope, source_id, asset);
            if let Some(existing) = self.jobs.get(&key).cloned() {
                // The feature contract for this port is that a missing receipt
                // is not counted as backed up and is re-uploaded when discovery
                // sees the asset again. Other held states remain user-owned.
                if existing.status == BackupJobStatus::Missing {
                    let mut job = existing;
                    job.status = BackupJobStatus::Pending;
                    job.attempts = 0;
                    job.next_attempt_at = 0;
                    job.last_error.clear();
                    job.path = asset.path.clone();
                    job.name = asset.name.clone();
                    job.rel_dir = asset.rel_dir.clone();
                    job.size = asset.size;
                    job.modified_at = asset.modified_at;
                    job.captured_at = asset.captured_at;
                    job.updated_at = now;
                    events.push(LedgerEvent::Job { job });
                }
                continue;
            }

            // Obsolete unfinished versions are superseded. Complete receipts of
            // older versions stay forever; they are proof those exact bytes were
            // backed up and do not make the new version redundant.
            let obsolete: Vec<String> = self
                .jobs
                .values()
                .filter(|j| {
                    j.source_id == source_id
                        && j.asset_id == asset.asset_id
                        && j.resource_id == asset.resource_id
                        && j.version != asset.version
                        && matches!(j.status, BackupJobStatus::Pending | BackupJobStatus::Error)
                })
                .map(|j| j.key.clone())
                .collect();
            for key in obsolete {
                events.push(LedgerEvent::JobRemoved { key });
            }

            let too_large = asset.size > BACKUP_MAX_FILE_BYTES;
            let job = BackupJob {
                key: key.clone(),
                source_id: source_id.to_string(),
                asset_id: asset.asset_id.clone(),
                version: asset.version.clone(),
                path: asset.path.clone(),
                name: asset.name.clone(),
                media_type: normalized_media_kind(asset).to_string(),
                resource_id: asset.resource_id.clone(),
                modified_at: asset.modified_at,
                captured_at: asset.captured_at,
                rel_dir: asset.rel_dir.clone(),
                size: asset.size,
                status: if too_large {
                    BackupJobStatus::Error
                } else {
                    BackupJobStatus::Pending
                },
                attempts: 0,
                next_attempt_at: if too_large { i64::MAX } else { 0 },
                last_error: if too_large {
                    OVERSIZE_REASON.to_string()
                } else {
                    String::new()
                },
                remote_message_id: 0,
                remote_file_id: String::new(),
                created_at: now,
                updated_at: now,
            };
            events.push(LedgerEvent::Job { job });
            added += 1;
        }
        self.commit_events(events)?;
        Ok(added)
    }

    /// Persist a scan checkpoint. `expected_cursor` is compared to the durable
    /// cursor so pages overtaken by another scan cannot commit out of order.
    pub fn commit_scan_checkpoint(
        &mut self,
        source_id: &str,
        expected_cursor: &str,
        next_cursor: &str,
        complete: bool,
    ) -> Result<()> {
        if expected_cursor.len() > 1024 || next_cursor.len() > 1024 {
            bail!("backup scan cursor too long");
        }
        let Some(mut source) = self.sources.get(source_id).cloned() else {
            bail!("backup source not found");
        };
        if source.scan_cursor != expected_cursor {
            return Err(anyhow!("backup scan cursor changed"));
        }
        source.scan_cursor = next_cursor.to_string();
        source.scan_complete = complete;
        self.commit_events(vec![LedgerEvent::Source { source }])
    }

    /// Claim at most one eligible job. Pending jobs are FIFO; errored jobs join
    /// the same ordering once their backoff deadline has passed.
    pub fn claim_next(&mut self, now: i64) -> Result<Option<BackupJob>> {
        let settings = self.settings.clone();
        if !settings.enabled || settings.manual_paused {
            return Ok(None);
        }
        let candidate = self
            .jobs
            .values()
            .filter(|j| {
                let source_enabled = self
                    .sources
                    .get(&j.source_id)
                    .map(|s| s.enabled)
                    .unwrap_or(false);
                source_enabled
                    && match j.status {
                        BackupJobStatus::Pending => true,
                        BackupJobStatus::Error => j.next_attempt_at <= now,
                        _ => false,
                    }
                    && (j.media_type == "photo" && settings.photos
                        || j.media_type == "video" && settings.videos)
            })
            .min_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.key.cmp(&b.key))
            })
            .cloned();
        let Some(mut job) = candidate else {
            return Ok(None);
        };
        if job.size > BACKUP_MAX_FILE_BYTES {
            job.status = BackupJobStatus::Error;
            job.next_attempt_at = i64::MAX;
            job.last_error = OVERSIZE_REASON.to_string();
            job.updated_at = now;
            self.commit_events(vec![LedgerEvent::Job { job }])?;
            return Ok(None);
        }
        job.status = BackupJobStatus::Uploading;
        job.updated_at = now;
        self.commit_events(vec![LedgerEvent::Job { job: job.clone() }])?;
        Ok(Some(job))
    }

    pub fn complete_job(&mut self, key: &str, remote_message_id: i64, now: i64) -> Result<()> {
        if remote_message_id <= 0 {
            bail!("backup receipt has no remote identity");
        }
        let mut job = self.job_mut_clone(key)?;
        job.status = BackupJobStatus::Complete;
        job.remote_message_id = remote_message_id;
        job.remote_file_id = format!("f:{remote_message_id}");
        job.last_error.clear();
        job.updated_at = now;
        self.commit_events(vec![LedgerEvent::Job { job }])
    }

    /// Ordinary failure: consumes one attempt and schedules exponential backoff
    /// from the moment the attempt finished. The eighth failure pauses the job.
    pub fn fail_job(&mut self, key: &str, error: &str, now: i64) -> Result<BackupJobStatus> {
        self.fail_job_with_policy(
            key,
            error,
            now,
            DEFAULT_MAX_ATTEMPTS,
            DEFAULT_BASE_BACKOFF_SECS,
        )
    }

    pub fn fail_job_with_policy(
        &mut self,
        key: &str,
        error: &str,
        now: i64,
        max_attempts: u32,
        base_backoff_secs: i64,
    ) -> Result<BackupJobStatus> {
        let mut job = self.job_mut_clone(key)?;
        job.attempts = job.attempts.saturating_add(1);
        let max_attempts = max_attempts.max(1);
        job.status = if job.attempts >= max_attempts {
            BackupJobStatus::Paused
        } else {
            BackupJobStatus::Error
        };
        let shift = (job.attempts.saturating_sub(1)).min(10);
        let multiplier = 1i64.checked_shl(shift).unwrap_or(1024);
        job.next_attempt_at =
            now.saturating_add(base_backoff_secs.max(1).saturating_mul(multiplier));
        job.last_error = error.to_string();
        job.updated_at = now;
        let status = job.status;
        self.commit_events(vec![LedgerEvent::Job { job }])?;
        Ok(status)
    }

    /// Preparation stopped before any Telegram object send was attempted. This
    /// returns work to pending without consuming its retry budget.
    pub fn defer_job(&mut self, key: &str, now: i64) -> Result<()> {
        let mut job = self.job_mut_clone(key)?;
        job.status = BackupJobStatus::Pending;
        job.next_attempt_at = 0;
        job.last_error.clear();
        job.updated_at = now;
        self.commit_events(vec![LedgerEvent::Job { job }])
    }

    /// A Telegram object send was attempted but no positive receipt came back.
    /// Re-sending automatically could duplicate the object, so the row rests in
    /// paused until explicit Retry.
    pub fn hold_uncertain_job(&mut self, key: &str, error: &str, now: i64) -> Result<()> {
        let mut job = self.job_mut_clone(key)?;
        job.status = BackupJobStatus::Paused;
        job.last_error = if error.is_empty() {
            "upload interrupted; remote outcome unknown".to_string()
        } else {
            error.to_string()
        };
        job.updated_at = now;
        self.commit_events(vec![LedgerEvent::Job { job }])
    }

    /// Startup recovery: a process cannot die halfway through a job and know
    /// whether Telegram accepted the final write, so uploading rows are held
    /// rather than blindly duplicated.
    pub fn recover_interrupted(&mut self, now: i64) -> Result<usize> {
        let events: Vec<LedgerEvent> = self
            .jobs
            .values()
            .filter(|j| j.status == BackupJobStatus::Uploading)
            .cloned()
            .map(|mut j| {
                j.status = BackupJobStatus::Paused;
                j.last_error = "upload interrupted; remote outcome unknown".to_string();
                j.updated_at = now;
                LedgerEvent::Job { job: j }
            })
            .collect();
        let n = events.len();
        self.commit_events(events)?;
        Ok(n)
    }

    pub fn retry_errors(&mut self, now: i64) -> Result<usize> {
        let events: Vec<LedgerEvent> = self
            .jobs
            .values()
            .filter(|j| {
                matches!(
                    j.status,
                    BackupJobStatus::Error | BackupJobStatus::Paused | BackupJobStatus::Missing
                )
            })
            .cloned()
            .map(|mut j| {
                j.status = BackupJobStatus::Pending;
                j.attempts = 0;
                j.next_attempt_at = 0;
                j.last_error.clear();
                j.updated_at = now;
                LedgerEvent::Job { job: j }
            })
            .collect();
        let n = events.len();
        self.commit_events(events)?;
        Ok(n)
    }

    pub fn retry_job(&mut self, key: &str, now: i64) -> Result<bool> {
        let mut job = self.job_mut_clone(key)?;
        if !matches!(
            job.status,
            BackupJobStatus::Error | BackupJobStatus::Paused | BackupJobStatus::Missing
        ) {
            return Ok(false);
        }
        job.status = BackupJobStatus::Pending;
        job.attempts = 0;
        job.next_attempt_at = 0;
        job.last_error.clear();
        job.updated_at = now;
        self.commit_events(vec![LedgerEvent::Job { job }])?;
        Ok(true)
    }

    /// Compare a bounded slice of complete/missing receipts with the namespace
    /// projection. `presence` must answer conservatively: Unknown whenever the
    /// projection frontier has not passed the receipt's message id.
    pub fn reconcile_receipts(
        &mut self,
        mut presence: impl FnMut(i64) -> ReceiptPresence,
        budget: usize,
        now: i64,
    ) -> Result<ReceiptSweep> {
        let budget = if budget == 0 { RECEIPT_BATCH } else { budget };
        let mut sweep = ReceiptSweep::default();
        let mut cursor = self.settings.receipt_cursor;
        while sweep.examined < budget {
            let size = RECEIPT_BATCH.min(budget - sweep.examined);
            let receipts = self.receipt_page(cursor, size);
            if receipts.is_empty() {
                sweep.complete = true;
                break;
            }
            let mut events = Vec::new();
            let mut present_ids = BTreeSet::new();
            let mut gone_ids = BTreeSet::new();
            for id in &receipts {
                match presence(*id) {
                    ReceiptPresence::Present => {
                        present_ids.insert(*id);
                    }
                    ReceiptPresence::Gone => {
                        gone_ids.insert(*id);
                    }
                    ReceiptPresence::Unknown => {}
                }
            }
            for job in self.jobs.values() {
                if gone_ids.contains(&job.remote_message_id)
                    && job.status == BackupJobStatus::Complete
                {
                    let mut j = job.clone();
                    j.status = BackupJobStatus::Missing;
                    j.last_error = RECEIPT_MISSING_REASON.to_string();
                    j.updated_at = now;
                    events.push(LedgerEvent::Job { job: j });
                    sweep.gone += 1;
                } else if present_ids.contains(&job.remote_message_id)
                    && job.status == BackupJobStatus::Missing
                {
                    let mut j = job.clone();
                    j.status = BackupJobStatus::Complete;
                    j.last_error.clear();
                    j.updated_at = now;
                    events.push(LedgerEvent::Job { job: j });
                    sweep.restored += 1;
                }
            }
            self.commit_events(events)?;
            sweep.examined += receipts.len();
            cursor = *receipts.last().unwrap();
            if receipts.len() < size {
                sweep.complete = true;
                break;
            }
        }
        if sweep.complete {
            cursor = 0;
        }
        if cursor != self.settings.receipt_cursor {
            let mut settings = self.settings.clone();
            settings.receipt_cursor = cursor;
            self.commit_events(vec![LedgerEvent::Settings { settings }])?;
        }
        Ok(sweep)
    }

    fn receipt_page(&self, after: i64, limit: usize) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .jobs
            .values()
            .filter(|j| {
                j.remote_message_id > after
                    && matches!(
                        j.status,
                        BackupJobStatus::Complete | BackupJobStatus::Missing
                    )
            })
            .map(|j| j.remote_message_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.truncate(limit);
        ids
    }

    pub fn status(&self) -> BackupStatusCounts {
        let mut out = BackupStatusCounts::default();
        let mut newest = 0i64;
        for job in self.jobs.values() {
            match job.status {
                BackupJobStatus::Pending => out.pending += 1,
                BackupJobStatus::Uploading => out.uploading += 1,
                BackupJobStatus::Complete => out.complete += 1,
                BackupJobStatus::Error => out.error += 1,
                BackupJobStatus::Paused => out.paused += 1,
                BackupJobStatus::Missing => out.missing += 1,
            }
            if !job.last_error.is_empty() && job.updated_at >= newest {
                newest = job.updated_at;
                out.last_error = job.last_error.clone();
            }
        }
        out
    }

    pub fn job(&self, key: &str) -> Option<&BackupJob> {
        self.jobs.get(key)
    }

    pub fn jobs(&self) -> Vec<&BackupJob> {
        self.jobs.values().collect()
    }

    fn job_mut_clone(&self, key: &str) -> Result<BackupJob> {
        self.jobs
            .get(key)
            .cloned()
            .with_context(|| format!("backup job {key} not found"))
    }

    fn commit_events(&mut self, events: Vec<LedgerEvent>) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        self.append_events(&events)?;
        let count = events.len();
        for event in events {
            self.apply_event(event);
        }
        self.events_since_compact += count;
        if self.events_since_compact >= COMPACT_AFTER_EVENTS {
            self.compact()?;
        }
        Ok(())
    }

    fn append_events(&self, events: &[LedgerEvent]) -> Result<()> {
        let mut raw = String::new();
        for event in events {
            raw.push_str(&serde_json::to_string(event)?);
            raw.push('\n');
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        f.write_all(raw.as_bytes())?;
        f.sync_all()?;
        Ok(())
    }

    fn apply_event(&mut self, event: LedgerEvent) {
        match event {
            LedgerEvent::Header { .. } => {}
            LedgerEvent::Settings { settings } => self.settings = settings,
            LedgerEvent::Source { source } => {
                self.sources.insert(source.id.clone(), source);
            }
            LedgerEvent::SourceRemoved { source_id } => {
                self.sources.remove(&source_id);
                let keys: Vec<String> = self
                    .jobs
                    .values()
                    .filter(|j| j.source_id == source_id && j.status != BackupJobStatus::Complete)
                    .map(|j| j.key.clone())
                    .collect();
                for key in keys {
                    self.jobs.remove(&key);
                }
            }
            LedgerEvent::Job { job } => {
                self.jobs.insert(job.key.clone(), job);
            }
            LedgerEvent::JobRemoved { key } => {
                self.jobs.remove(&key);
            }
        }
    }

    /// Rewrite the log as a minimal snapshot through a sibling temporary file.
    /// The temporary file is fsynced before rename, so a crash cannot produce a
    /// half-written ledger at the canonical path.
    pub fn compact(&mut self) -> Result<()> {
        let mut events = Vec::with_capacity(self.sources.len() + self.jobs.len() + 2);
        events.push(LedgerEvent::Header {
            version: LEDGER_FORMAT_VERSION,
            scope: self.scope.clone(),
        });
        events.push(LedgerEvent::Settings {
            settings: self.settings.clone(),
        });
        events.extend(
            self.sources
                .values()
                .cloned()
                .map(|source| LedgerEvent::Source { source }),
        );
        events.extend(
            self.jobs
                .values()
                .cloned()
                .map(|job| LedgerEvent::Job { job }),
        );
        let mut raw = String::new();
        for event in events {
            raw.push_str(&serde_json::to_string(&event)?);
            raw.push('\n');
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(raw.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        self.events_since_compact = 0;
        Ok(())
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn job_key(scope: &BackupScope, source_id: &str, asset: &BackupAsset) -> String {
    let payload = format!(
        "tdrive.photo-backup.v1\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
        scope.account_id,
        scope.drive_id,
        source_id,
        asset.asset_id,
        asset.version,
        asset.resource_id
    );
    hex::encode(sha2::Sha256::digest(payload.as_bytes()))
}

pub fn normalized_media_kind(asset: &BackupAsset) -> &'static str {
    let declared = asset.media_type.trim().to_ascii_lowercase();
    if declared.starts_with("image/") || declared == "photo" {
        return "photo";
    }
    if declared.starts_with("video/") || declared == "video" {
        return "video";
    }
    media_kind_for_name(&asset.name).unwrap_or("")
}

pub fn media_kind_for_name(name: &str) -> Option<&'static str> {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "heic" | "heif" | "webp" | "gif" | "tif" | "tiff" | "bmp"
        | "avif" | "dng" | "raw" | "arw" | "cr2" | "cr3" | "nef" | "orf" | "raf" | "rw2" => {
            Some("photo")
        }
        "mp4" | "mov" | "m4v" | "avi" | "mkv" | "webm" | "3gp" | "ts" => Some("video"),
        _ => None,
    }
}

fn media_allowed(asset: &BackupAsset, settings: &BackupSettings) -> bool {
    match normalized_media_kind(asset) {
        "photo" => settings.photos,
        "video" => settings.videos,
        _ => false,
    }
}

fn normalize_path_for_overlap(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut s = absolute.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        s = s.to_lowercase();
    }
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    s
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    let a = normalize_path_for_overlap(a);
    let b = normalize_path_for_overlap(b);
    a == b || a.starts_with(&(b.clone() + "/")) || b.starts_with(&(a + "/"))
}

/// Sanitize one path component for use as a cloud folder name. The layout is
/// recursive but component-local: path separators, control characters, dot
/// segments and empty names can never alter the destination tree shape.
pub fn sanitize_folder_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        if c == '/' || c == '\\' || c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    let out = out.trim().trim_end_matches('.').trim().to_string();
    if out.is_empty() || out == "." || out == ".." {
        "folder".to_string()
    } else {
        out.chars().take(120).collect()
    }
}

/// Split a host-supplied relative folder chain into sanitized components.
pub fn sanitize_rel_dir(rel_dir: &str) -> Vec<String> {
    rel_dir
        .split(['/', '\\'])
        .filter(|s| !s.trim().is_empty() && *s != "." && *s != "..")
        .map(sanitize_folder_component)
        .collect()
}
