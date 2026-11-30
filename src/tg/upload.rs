//! Upload engine — single files, archives, directory walks, multipart
//! staging, byte-level MTProto session resume, and journal reconciliation.
use super::*;
use crate::remote::{CheckpointHook, new_upload_session, upload_file_session};
use base64::Engine as _;

const SINGLE_SESSION_PART: i32 = -1;
const B64: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::URL_SAFE_NO_PAD;

fn encrypted_staging_path(uuid: &str) -> PathBuf {
    config::staging_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(format!("tdrive-enc-{uuid}.bin"))
}

/// A file is published when the namespace contains a visibility op tagged
/// with the same upload uuid. This covers the crash window after Telegram
/// accepted the op but before the local journal caught up.
fn published_upload_msg(ns: &Namespace, upload_uuid: &str) -> Option<i64> {
    ns.files
        .values()
        .find(|f| f.upload_uuid == upload_uuid)
        .map(|f| f.msg_id)
}

/// Reconcile a journaled job with the projected op log. Returns true when
/// the file is already visible; otherwise fills in any part message ids the
/// projection proves were accepted. Only exact `(index, size)` part matches
/// are reused — wrong-size messages can never satisfy a receipt.
fn reconcile_upload_job(ns: &Namespace, job: &mut UploadJob) -> bool {
    if let Some(msg_id) = published_upload_msg(ns, &job.upload_uuid) {
        job.manifest_msg_id = Some(msg_id);
        return true;
    }
    if job.is_multipart() {
        for (pix, msg_id, size) in ns.part_entries(&job.upload_uuid) {
            if let Some(p) = job.parts.get_mut(pix as usize) {
                if p.index == pix && p.size == size {
                    p.msg_id = Some(msg_id);
                }
            }
        }
    }
    false
}

pub(super) fn uploaded_bytes(job: &UploadJob) -> i64 {
    if job.is_multipart() {
        job.parts
            .iter()
            .map(|p| {
                if p.msg_id.is_some() {
                    p.size
                } else {
                    p.session.as_ref().map(|s| s.accepted_bytes()).unwrap_or(0)
                }
            })
            .sum()
    } else {
        job.single_session
            .as_ref()
            .map(|s| s.accepted_bytes())
            .unwrap_or(0)
    }
}

async fn patch_upload_job(
    ctx: &TransferCtx,
    uuid: &str,
    local_path: Option<PathBuf>,
    stored_size: Option<i64>,
    parts: Option<Vec<PartReceipt>>,
    enc_salt_b64: Option<String>,
    enc_header_b64: Option<String>,
    manifest_msg_id: Option<i64>,
    paused: Option<bool>,
) -> Result<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    ctx.journal(Command::UploadJobPatch {
        uuid: uuid.to_string(),
        local_path,
        stored_size,
        parts,
        enc_salt_b64,
        enc_header_b64,
        manifest_msg_id,
        paused,
        ack: Some(tx),
    });
    let ok = rx.await.context("worker stopped while journaling upload")?;
    anyhow::ensure!(ok, "upload job is no longer journaled");
    Ok(())
}

async fn patch_upload_session(
    ctx: &TransferCtx,
    uuid: &str,
    part_index: i32,
    session: TelegramUploadSession,
) -> Result<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    ctx.journal(Command::UploadSessionPatch {
        uuid: uuid.to_string(),
        part_index,
        session,
        ack: Some(tx),
    });
    let ok = rx.await.context("worker stopped while journaling upload")?;
    anyhow::ensure!(ok, "upload session is no longer journaled");
    Ok(())
}

async fn confirm_chunk(
    ctx: &TransferCtx,
    uuid: String,
    part_index: i32,
    receipt: UploadChunkReceipt,
) -> Result<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    ctx.journal(Command::UploadChunkConfirmed {
        uuid,
        part_index,
        receipt,
        ack: tx,
    });
    let ok = rx.await.context("worker stopped while journaling chunk")?;
    anyhow::ensure!(ok, "upload chunk receipt rejected by journal");
    Ok(())
}

fn chunk_checkpoint(ctx: &TransferCtx, uuid: &str, part_index: i32) -> CheckpointHook {
    let ctx = ctx.clone();
    let uuid = uuid.to_string();
    std::sync::Arc::new(move |receipt| {
        let ctx = ctx.clone();
        let uuid = uuid.clone();
        Box::pin(async move { confirm_chunk(&ctx, uuid, part_index, receipt).await })
    })
}

/// Prepare the exact byte stream a job uploads. Encrypted jobs persist the
/// TDE1 salt/header before encryption starts, then regenerate the identical
/// ciphertext stream on every resume. Regeneration is deliberate: a torn or
/// partially flushed staged ciphertext is never trusted just because its
/// length looks right.
async fn prepare_upload_bytes(ctx: &TransferCtx, job: &mut UploadJob) -> Result<()> {
    if !job.source_identity_matches() {
        anyhow::bail!("upload source changed or is missing — refusing to mix byte streams");
    }
    if !job.encrypted {
        job.local_path = job.source_path.clone();
        return Ok(());
    }

    let plaintext_size = job.logical_source_size() as u64;
    let header = if job.enc_header_b64.is_empty() {
        let header = crypto::new_tde1_header(plaintext_size)?;
        let encoded = crypto::encode_tde1_header(&header);
        let header_b64 = B64.encode(encoded);
        let salt_b64 = B64.encode(header.salt);
        patch_upload_job(
            ctx,
            &job.upload_uuid,
            None,
            None,
            None,
            Some(salt_b64.clone()),
            Some(header_b64.clone()),
            None,
            None,
        )
        .await?;
        job.enc_salt_b64 = salt_b64;
        job.enc_header_b64 = header_b64;
        header
    } else {
        let bytes = B64
            .decode(&job.enc_header_b64)
            .context("stored encryption header is corrupt")?;
        crypto::decode_tde1_header(&bytes).context("stored encryption header is corrupt")?
    };

    let master = ctx.wait_for_master_key().await?;
    let ct_path = encrypted_staging_path(&job.upload_uuid);
    let pt = job.source_path.clone();
    let ct = ct_path.clone();
    let stored_len = tokio::task::spawn_blocking(move || {
        crypto::encrypt_file_with_header(&master, &pt, &ct, &header)
    })
    .await?? as i64;
    job.local_path = ct_path.clone();
    job.stored_size = stored_len;

    if job.is_multipart() {
        for (i, p) in job.parts.iter_mut().enumerate() {
            let start = i as i64 * MAX_PART_BYTES;
            p.size = (job.stored_size - start).min(MAX_PART_BYTES);
        }
    }
    patch_upload_job(
        ctx,
        &job.upload_uuid,
        Some(ct_path),
        Some(job.stored_size),
        job.is_multipart().then(|| job.parts.clone()),
        None,
        None,
        None,
        None,
    )
    .await?;
    Ok(())
}

/// Return a durable, source-verified MTProto session for one uploaded byte
/// range. Accepted chunks are re-hashed locally before reuse; mismatches are
/// forgotten and uploaded again rather than mixed into the output stream.
async fn verified_upload_session(
    ctx: &TransferCtx,
    job: &UploadJob,
    part_index: i32,
    base_offset: u64,
    size: u64,
) -> Result<TelegramUploadSession> {
    let existing = if part_index == SINGLE_SESSION_PART {
        job.single_session.clone()
    } else {
        job.parts
            .get(part_index as usize)
            .and_then(|p| p.session.clone())
    };
    let mut session = match existing {
        Some(s) => {
            anyhow::ensure!(
                s.size == size as i64,
                "journaled upload session size mismatch"
            );
            s
        }
        None => {
            let s = new_upload_session(&job.local_path, base_offset, size).await?;
            patch_upload_session(ctx, &job.upload_uuid, part_index, s.clone()).await?;
            s
        }
    };

    if session.accepted.is_empty() {
        return Ok(session);
    }
    let mut verifying = session.clone();
    let path = job.local_path.clone();
    let (verification, verified) = tokio::task::spawn_blocking(move || {
        let verification = verifying.verify_accepted(&path, base_offset)?;
        Ok::<_, anyhow::Error>((verification, verifying))
    })
    .await??;
    session = verified;
    if verification.dropped > 0 {
        patch_upload_session(ctx, &job.upload_uuid, part_index, session.clone()).await?;
    }
    Ok(session)
}

impl Worker {
    pub(super) async fn resume_uploads(&mut self) -> Result<()> {
        let channel_id = self
            .channel()
            .map(|p| p.id.bare_id_unchecked())
            .unwrap_or(0);
        // Rows with a publication id are finished by definition; they only
        // exist when the process died in the small post-publish cleanup gap.
        self.journal.uploads.retain(|j| j.manifest_msg_id.is_none());
        let jobs: Vec<UploadJob> = self
            .journal
            .resumable_uploads(channel_id)
            .into_iter()
            .cloned()
            .collect();
        for mut job in jobs {
            if self
                .cancels
                .contains_key(&upload_transfer_id(&job.upload_uuid))
            {
                continue;
            }
            // Reconcile before retrying anything: an uncertain manifest or
            // part publication may already be visible in the freshly synced
            // namespace, in which case no byte is sent again.
            let published = reconcile_upload_job(&self.namespace, &mut job);
            if published {
                self.journal
                    .uploads
                    .retain(|j| j.upload_uuid != job.upload_uuid);
                self.save_journal();
                continue;
            }
            if let Some(stored) = self
                .journal
                .uploads
                .iter_mut()
                .find(|j| j.upload_uuid == job.upload_uuid)
            {
                *stored = job.clone();
            }
            if !job.source_identity_matches() {
                if let Some(stored) = self
                    .journal
                    .uploads
                    .iter_mut()
                    .find(|j| j.upload_uuid == job.upload_uuid)
                {
                    stored.paused = true;
                }
                let id = upload_transfer_id(&job.upload_uuid);
                self.paused_uploads.insert(id.clone());
                self.emit(Event::Transfer(TransferUpdate {
                    id,
                    label: job.name.clone(),
                    sent: uploaded_bytes(&job),
                    total: job.stored_size,
                    state: TransferState::Paused,
                }));
                self.emit(Event::Error {
                    context: "upload",
                    message: format!(
                        "{}: source changed or is missing; upload paused instead of mixing bytes",
                        job.name
                    ),
                });
                self.save_journal();
                continue;
            }
            self.save_journal();
            let id = upload_transfer_id(&job.upload_uuid);
            let name = job.name.clone();
            let multipart = job.is_multipart();
            let spawn = if multipart {
                self.spawn_cancellable(&id, &name, move |ctx| async move {
                    Self::run_upload_task(&ctx, job).await
                })
            } else {
                self.spawn_cancellable(&id, &name, move |ctx| async move {
                    Self::run_single_upload_task(&ctx, job).await
                })
            };
            if let Err(e) = spawn {
                self.emit(Event::Error {
                    context: "upload",
                    message: format!("{e:#}"),
                });
            }
        }
        // Journaled downloads restart too — confirmed_bytes resumes
        // each one mid-part. Without this a dead app meant starting over.
        let jobs: Vec<crate::journal::DownloadJob> = self
            .journal
            .downloads
            .iter()
            .filter(|j| j.channel_id == channel_id)
            .cloned()
            .collect();
        for job in jobs {
            if !job.dest.parent().map(|p| p.exists()).unwrap_or(false) {
                self.journal.downloads.retain(|j| j.file_id != job.file_id);
                continue;
            }
            let id = download_transfer_id(&job.file_id);
            if self.cancels.contains_key(&id) {
                continue;
            }
            let name = job.name.clone();
            if let Err(e) = self.spawn_cancellable(&id, &name, move |ctx| async move {
                Self::run_download_task(&ctx, job).await
            }) {
                self.emit(Event::Error {
                    context: "download",
                    message: format!("{e:#}"),
                });
            }
        }
        self.save_journal();
        Ok(())
    }

    /// Remote "name (2)" dedup — the namespace check catches names that
    /// already exist; `reserved_names` covers ones this session queued
    /// before the projection sees them. Reserved entries aren't
    /// released: a name tried once stays unavailable, which errs on
    /// renaming rather than colliding.
    pub(super) fn unique_remote_name(&mut self, parent: &str, name: &str) -> String {
        let taken = |n: &str| {
            self.namespace.list(parent).iter().any(|e| e.name() == n)
                || self.reserved_names.contains(&format!("{parent}\0{n}"))
        };
        let pick = if taken(name) {
            let (stem, ext) = match name.rsplit_once('.') {
                Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
                _ => (name.to_string(), String::new()),
            };
            (1..1000)
                .map(|i| format!("{stem} ({i}){ext}"))
                .find(|c| !taken(c))
                .unwrap_or_else(|| name.to_string())
        } else {
            name.to_string()
        };
        self.reserved_names.insert(format!("{parent}\0{pick}"));
        pick
    }

    pub(super) async fn upload(&mut self, path: PathBuf, parent: String) -> Result<()> {
        self.upload_keyed(path, parent, uuid::Uuid::new_v4().to_string())
            .await
    }

    /// `key` drives the transfer id — a resumed upload re-runs under its
    /// original id so the row continues in place. Every upload, including a
    /// single-body file, is journaled before its task starts.
    pub(super) async fn upload_keyed(
        &mut self,
        path: PathBuf,
        parent: String,
        key: String,
    ) -> Result<()> {
        if let Some(job) = self
            .journal
            .uploads
            .iter()
            .find(|j| j.upload_uuid == key)
            .cloned()
        {
            let id = upload_transfer_id(&key);
            let name = job.name.clone();
            return if job.is_multipart() {
                self.spawn_cancellable(&id, &name, move |ctx| async move {
                    Self::run_upload_task(&ctx, job).await
                })
            } else {
                self.spawn_cancellable(&id, &name, move |ctx| async move {
                    Self::run_single_upload_task(&ctx, job).await
                })
            };
        }

        let plaintext_size = std::fs::metadata(&path).context("stat upload")?.len() as i64;
        let (source_size, source_mtime_secs, source_mtime_nanos) =
            crate::journal::source_identity(&path);
        // TDrive rejects empty plaintext only when unencrypted — the TDE1
        // header makes the stored ciphertext non-empty.
        let encrypted = self.master_key.lock().unwrap().is_some();
        if plaintext_size == 0 && !encrypted {
            return Err(anyhow!("empty files can't be uploaded"));
        }
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "unnamed".into());
        let name = self.unique_remote_name(&parent, &name);

        if plaintext_size > LARGE_FILE_MAX_BYTES {
            return Err(anyhow!("file exceeds the maximum upload size"));
        }
        let stored_size = if encrypted {
            crypto::ciphertext_size(plaintext_size as u64) as i64
        } else {
            plaintext_size
        };
        let channel_id = self.channel()?.id.bare_id_unchecked();
        let multipart = stored_size > MAX_PART_BYTES;
        let parts = if multipart {
            let part_count = (stored_size + MAX_PART_BYTES - 1) / MAX_PART_BYTES;
            if part_count as usize > MAX_PARTS {
                return Err(anyhow!("file would exceed the {MAX_PARTS} part limit"));
            }
            (0..part_count as usize)
                .map(|i| {
                    let start = i as i64 * MAX_PART_BYTES;
                    PartReceipt {
                        index: i as i32,
                        msg_id: None,
                        size: (stored_size - start).min(MAX_PART_BYTES),
                        session: None,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let job = UploadJob {
            upload_uuid: key.clone(),
            channel_id,
            local_path: path.clone(),
            source_path: path.clone(),
            name,
            parent,
            stored_size,
            plaintext_size,
            source_size,
            source_mtime_secs,
            source_mtime_nanos,
            encrypted,
            enc_salt_b64: String::new(),
            enc_header_b64: String::new(),
            paused: false,
            batch_id: self
                .upload_queue
                .batches()
                .find(|b| b.file(&key).is_some())
                .map(|b| b.id.clone())
                .unwrap_or_default(),
            transient_source: false,
            parts,
            single_session: None,
            manifest_msg_id: None,
            started_at: ops::unix_now(),
        };
        self.journal.uploads.push(job.clone());
        self.save_journal();
        let id = upload_transfer_id(&key);
        let label = job.name.clone();
        if job.is_multipart() {
            self.spawn_cancellable(&id, &label, move |ctx| async move {
                Self::run_upload_task(&ctx, job).await
            })
        } else {
            self.spawn_cancellable(&id, &label, move |ctx| async move {
                Self::run_single_upload_task(&ctx, job).await
            })
        }
    }

    fn emit_batch_snapshot(&mut self, batch: &UploadBatch) {
        let aggregate = batch.aggregate();
        let bytes_per_sec = if matches!(
            batch.state,
            UploadBatchState::Active | UploadBatchState::Paused
        ) {
            self.batch_meter
                .get(&batch.id)
                .map(|(started, _)| {
                    let secs = started.elapsed().as_secs_f64().max(0.001);
                    (aggregate.sent_bytes as f64 / secs) as i64
                })
                .unwrap_or(0)
        } else {
            0
        };
        self.emit(Event::UploadBatch(UploadBatchUpdate {
            id: batch.id.clone(),
            state: batch.state,
            total_files: aggregate.total_files,
            completed_files: aggregate.completed_files,
            failed_files: aggregate.failed_files,
            cancelled_files: aggregate.cancelled_files,
            total_bytes: aggregate.total_bytes,
            sent_bytes: aggregate.sent_bytes,
            bytes_per_sec,
            files: batch.files.clone(),
        }));
    }

    pub(super) fn emit_batch_update(&mut self, batch_id: &str) {
        if let Some(batch) = self.upload_queue.get(batch_id).cloned() {
            self.emit_batch_snapshot(&batch);
        }
    }

    fn batch_scan_key(batch_id: &str) -> String {
        format!("ubscan:{batch_id}")
    }

    /// Activate the next per-drive waiting batch when the active slot is
    /// free. Paused batches deliberately keep the slot so FIFO order cannot
    /// be jumped while their in-flight files drain.
    async fn pump_upload_queue(&mut self) -> Result<()> {
        let channel_id = self
            .channel()
            .map(|p| p.id.bare_id_unchecked())
            .unwrap_or(0);
        if channel_id == 0 || self.upload_queue.has_open_batch(channel_id) {
            return Ok(());
        }
        let Some(batch_id) = self.upload_queue.next_waiting(channel_id) else {
            return Ok(());
        };
        self.upload_queue.activate(&batch_id)?;
        self.batch_meter
            .insert(batch_id.clone(), (std::time::Instant::now(), 0));
        self.emit_batch_update(&batch_id);
        let Some(batch) = self.upload_queue.get(&batch_id).cloned() else {
            return Ok(());
        };
        if batch.scan_done {
            // A retry reactivates already-discovered failed files; it must
            // not rescan and duplicate the files that succeeded.
            return self.pump_batch_files(&batch_id).await;
        }
        let token = CancellationToken::new();
        self.cancels
            .insert(Self::batch_scan_key(&batch_id), token.clone());
        let ctx = self.transfer_ctx(token)?;
        tokio::spawn(async move {
            let result = Self::upload_items_task(
                &ctx,
                batch.id.clone(),
                batch.items,
                batch.parent,
                batch.wrap,
            )
            .await;
            ctx.journal(Command::BatchScanDone {
                batch_id: batch.id,
                error: result.err().map(|e| format!("{e:#}")),
            });
        });
        Ok(())
    }

    /// Start pending batch files up to the configured upload concurrency.
    /// Tasks that are already running are left alone — batch pause only
    /// closes the gate in front of unstarted files.
    pub(super) async fn pump_batch_files(&mut self, batch_id: &str) -> Result<()> {
        let Some(batch) = self.upload_queue.get(batch_id) else {
            return Ok(());
        };
        if batch.state != UploadBatchState::Active {
            return Ok(());
        }
        let active = batch
            .files
            .iter()
            .filter(|f| f.state == UploadFileState::Active)
            .count();
        let capacity = self.upload_limit.saturating_sub(active);
        let to_start: Vec<UploadBatchFile> = batch
            .files
            .iter()
            .filter(|f| f.state == UploadFileState::Pending)
            .take(capacity)
            .cloned()
            .collect();
        for file in to_start {
            let _ = self
                .upload_queue
                .mark_file(&file.key, UploadFileState::Active, None);
            self.emit_batch_update(batch_id);
            if let Err(e) = self
                .upload_keyed(file.path.clone(), file.parent.clone(), file.key.clone())
                .await
            {
                let _ = self.upload_queue.mark_file(
                    &file.key,
                    UploadFileState::Failed,
                    Some(format!("{e:#}")),
                );
                self.emit_batch_update(batch_id);
            }
        }
        Ok(())
    }

    pub(super) async fn finish_batch_if_ready(&mut self, batch_id: &str) -> Result<()> {
        if self.upload_queue.finalize_if_ready(batch_id).is_some() {
            self.cancels.remove(&Self::batch_scan_key(batch_id));
            self.emit_batch_update(batch_id);
            self.pump_upload_queue().await?;
        } else {
            self.emit_batch_update(batch_id);
        }
        Ok(())
    }

    pub(super) fn pause_upload_batch(&mut self, id: &str) -> Result<()> {
        self.upload_queue.pause(id)?;
        self.emit_batch_update(id);
        Ok(())
    }

    pub(super) async fn resume_upload_batch(&mut self, id: &str) -> Result<()> {
        self.upload_queue.resume(id)?;
        self.emit_batch_update(id);
        self.pump_batch_files(id).await
    }

    pub(super) async fn cancel_upload_batch(&mut self, id: &str) -> Result<()> {
        self.upload_queue.cancel(id)?;
        if let Some(token) = self.cancels.remove(&Self::batch_scan_key(id)) {
            token.cancel();
        }
        let active_keys: Vec<String> = self
            .upload_queue
            .get(id)
            .map(|b| {
                b.files
                    .iter()
                    .filter(|f| f.state == UploadFileState::Active)
                    .map(|f| f.key.clone())
                    .collect()
            })
            .unwrap_or_default();
        for key in active_keys {
            let _ = self.cancel(&upload_transfer_id(&key)).await;
        }
        self.emit_batch_update(id);
        self.pump_upload_queue().await?;
        Ok(())
    }

    pub(super) async fn remove_upload_batch(&mut self, id: &str) -> Result<()> {
        let batch = self.upload_queue.remove_waiting(id)?;
        self.emit_batch_snapshot(&batch);
        self.pump_upload_queue().await?;
        Ok(())
    }

    pub(super) async fn retry_upload_batch(&mut self, id: &str) -> Result<()> {
        self.upload_queue.retry_failed(id)?;
        self.batch_meter
            .insert(id.to_string(), (std::time::Instant::now(), 0));
        self.emit_batch_update(id);
        self.pump_upload_queue().await
    }

    /// Confirming UploadItems creates a batch envelope; the scanner only
    /// starts when this batch reaches the front of the per-drive FIFO queue.
    pub(super) async fn upload_items(
        &mut self,
        items: Vec<PathBuf>,
        parent: String,
        wrap: Option<String>,
    ) -> Result<()> {
        let channel_id = self.channel()?.id.bare_id_unchecked();
        let batch = UploadBatch::new(
            uuid::Uuid::new_v4().to_string(),
            channel_id,
            items,
            parent,
            wrap,
        );
        let id = batch.id.clone();
        self.upload_queue.enqueue(batch)?;
        self.emit_batch_update(&id);
        self.pump_upload_queue().await
    }

    /// Background scanner for one batch: files stream into the queue the
    /// moment they're discovered — parent dirs are referenced by uuid so
    /// landing before a mkdir is self-healing. mkdir ops send concurrently
    /// (bounded) so a deep tree doesn't trickle.
    pub(super) async fn upload_items_task(
        ctx: &TransferCtx,
        batch_id: String,
        items: Vec<PathBuf>,
        parent: String,
        wrap: Option<String>,
    ) -> Result<()> {
        let (mkdir_tx, mut mkdir_rx) = mpsc::unbounded_channel::<String>();
        let ctx2 = ctx.clone();
        let sender = tokio::spawn(async move {
            while let Some(header) = mkdir_rx.recv().await {
                if let Ok(id) = ctx2.send_op(&header).await {
                    ctx2.op_applied(header, id);
                }
            }
        });
        let push_mkdir = |obj: String, parent: String, name: String| {
            let _ = mkdir_tx.send(wire::format(&ops::mkdir_with_id(obj, parent, name)));
        };

        let mut top = parent;
        if let Some(name) = wrap.filter(|n| !n.trim().is_empty()) {
            let root_obj = wire::new_folder_id();
            push_mkdir(root_obj.clone(), top, name);
            top = root_obj;
        }

        let mut queue = Vec::new();
        for item in items {
            if ctx.token.is_cancelled() {
                anyhow::bail!("upload batch scan cancelled");
            }
            if item.is_dir() {
                let obj = wire::new_folder_id();
                push_mkdir(
                    obj.clone(),
                    top.clone(),
                    item.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "folder".into()),
                );
                queue.push((item, obj));
            } else if item.is_file() {
                ctx.journal(Command::BatchFileDiscovered {
                    batch_id: batch_id.clone(),
                    path: item,
                    parent: top.clone(),
                });
            }
        }
        while let Some((d, pid)) = queue.pop() {
            if ctx.token.is_cancelled() {
                anyhow::bail!("upload batch scan cancelled");
            }
            let mut entries: Vec<_> = std::fs::read_dir(&d)?.filter_map(|e| e.ok()).collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let p = e.path();
                if p.is_dir() {
                    let obj = wire::new_folder_id();
                    push_mkdir(
                        obj.clone(),
                        pid.clone(),
                        e.file_name().to_string_lossy().to_string(),
                    );
                    queue.push((p, obj));
                } else if p.is_file() {
                    ctx.journal(Command::BatchFileDiscovered {
                        batch_id: batch_id.clone(),
                        path: p,
                        parent: pid.clone(),
                    });
                }
            }
        }
        drop(mkdir_tx);
        let _ = sender.await;
        Ok(())
    }
    /// `7z a` the picked items to staging, then upload the archive.
    /// Each item is appended with cwd = its parent so archive entries
    /// stay clean relative names instead of absolute paths.
    pub(super) async fn upload_archive(
        &mut self,
        items: Vec<PathBuf>,
        name: String,
        parent: String,
        password: Option<String>,
    ) -> Result<()> {
        let name = name.trim().trim_end_matches(".7z").replace('/', "-");
        let name = if name.is_empty() {
            "archive".into()
        } else {
            name
        };
        let out = config::staging_dir()
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(format!("{name}.7z"));
        // Password goes as its own arg pair — never spliced into a
        // flag — so spaces/metachars can't break the command.
        let pw = password.filter(|p| !p.is_empty());
        for item in &items {
            let Some(base) = item.file_name().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            let cwd = item
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."));
            let out2 = out.clone();
            let pw2 = pw.clone();
            let status = tokio::task::spawn_blocking(move || {
                let mut c = std::process::Command::new("7z");
                c.arg("a").arg("-t7z").arg(&out2).arg(&base);
                if let Some(p) = &pw2 {
                    c.arg(format!("-p{p}")).arg("-mhe=on");
                }
                c.current_dir(&cwd).status()
            })
            .await??;
            if !status.success() {
                return Err(anyhow!("7z archive failed (exit {status})"));
            }
        }
        self.upload(out, parent).await
    }

    /// Complete the Telegram chunk upload for a single-body file, publish
    /// its `f` op, and reconcile publication before sending anything again.
    pub(super) async fn run_single_upload_task(
        ctx: &TransferCtx,
        mut job: UploadJob,
    ) -> Result<()> {
        let permit = ctx.upload_sem.acquire().await;
        prepare_upload_bytes(ctx, &mut job).await?;
        let transfer_id = upload_transfer_id(&job.upload_uuid);

        if let Some(msg_id) = published_upload_msg(&ctx.remote.namespace(), &job.upload_uuid) {
            patch_upload_job(
                ctx,
                &job.upload_uuid,
                None,
                None,
                None,
                None,
                None,
                Some(msg_id),
                None,
            )
            .await?;
            ctx.journal(Command::TransferDone {
                id: transfer_id.clone(),
            });
            ctx.update(
                &transfer_id,
                &job.name,
                job.stored_size,
                job.stored_size,
                TransferState::Done,
            );
            if job.transient_source {
                let _ = std::fs::remove_file(&job.source_path);
            }
            return Ok(());
        }

        let session =
            verified_upload_session(ctx, &job, SINGLE_SESSION_PART, 0, job.stored_size as u64)
                .await?;
        let initially_done = session.accepted_bytes();
        ctx.update(
            &transfer_id,
            &job.name,
            initially_done,
            job.stored_size,
            TransferState::Active,
        );

        let uploaded = {
            let tx = ctx.tx.clone();
            let cmd = ctx.cmd.clone();
            let key = job.upload_uuid.clone();
            let id = transfer_id.clone();
            let label = job.name.clone();
            let total = job.stored_size;
            upload_file_session(
                &ctx.remote.client,
                &job.local_path,
                0,
                job.name.clone(),
                4,
                &session,
                move |sent| {
                    let _ = tx.try_send(Event::Transfer(TransferUpdate {
                        id: id.clone(),
                        label: label.clone(),
                        sent,
                        total,
                        state: TransferState::Active,
                    }));
                    let _ = cmd.send(Command::UploadFileProgress {
                        key: key.clone(),
                        sent,
                        total,
                    });
                },
                chunk_checkpoint(ctx, &job.upload_uuid, SINGLE_SESSION_PART),
                Some(ctx.token.clone()),
            )
            .await?
        };

        let caption = wire::format(&ops::file_upload(
            job.parent.clone(),
            job.name.clone(),
            job.stored_size,
            job.encrypted,
            job.plaintext_size,
            job.upload_uuid.clone(),
        ));
        let msg_id = ctx.remote.send_doc_op(ctx.peer, uploaded, &caption).await?;
        if msg_id <= 0 {
            anyhow::bail!("send outcome unknown (msg id 0)");
        }
        patch_upload_job(
            ctx,
            &job.upload_uuid,
            None,
            None,
            None,
            None,
            None,
            Some(msg_id),
            None,
        )
        .await?;
        ctx.op_applied(caption, msg_id);
        ctx.journal(Command::TransferDone {
            id: transfer_id.clone(),
        });
        ctx.update(
            &transfer_id,
            &job.name,
            job.stored_size,
            job.stored_size,
            TransferState::Done,
        );
        if job.local_path != job.source_path {
            let _ = std::fs::remove_file(&job.local_path);
        }
        drop(permit);
        Self::publish_renditions(
            ctx,
            &job.source_path,
            &job.name,
            msg_id,
            msg_id,
            "",
            job.encrypted,
        )
        .await;
        if job.transient_source {
            let _ = std::fs::remove_file(&job.source_path);
        }
        Ok(())
    }

    /// Continue (or start) a multipart journal job until the manifest lands.
    /// The upload state machine — runs on a spawned task so the command
    /// loop stays responsive; journal/namespace writes flow back via
    /// Commands on `ctx.cmd`.
    pub(super) async fn run_upload_task(ctx: &TransferCtx, mut job: UploadJob) -> Result<()> {
        let permit = ctx.upload_sem.acquire().await;
        prepare_upload_bytes(ctx, &mut job).await?;
        let transfer_id = upload_transfer_id(&job.upload_uuid);
        let mut done = uploaded_bytes(&job);
        ctx.update(
            &transfer_id,
            &job.name,
            done,
            job.stored_size,
            TransferState::Active,
        );

        if reconcile_upload_job(&ctx.remote.namespace(), &mut job) {
            patch_upload_job(
                ctx,
                &job.upload_uuid,
                None,
                None,
                None,
                None,
                None,
                job.manifest_msg_id,
                None,
            )
            .await?;
            ctx.journal(Command::TransferDone {
                id: transfer_id.clone(),
            });
            ctx.update(
                &transfer_id,
                &job.name,
                job.stored_size,
                job.stored_size,
                TransferState::Done,
            );
            if job.transient_source {
                let _ = std::fs::remove_file(&job.source_path);
            }
            return Ok(());
        }

        let token = &ctx.token;
        let pending: Vec<i32> = job.pending_parts();
        for idx in pending {
            if token.is_cancelled() {
                return Err(anyhow!("upload cancelled"));
            }
            let offset = idx as i64 * MAX_PART_BYTES;
            let size = job.parts[idx as usize].size;
            let session =
                verified_upload_session(ctx, &job, idx, offset as u64, size as u64).await?;
            job.parts[idx as usize].session = Some(session);
            let msg_id = Self::send_part(ctx, &job, idx, offset, size).await?;
            job.parts[idx as usize].msg_id = Some(msg_id);
            ctx.journal(Command::UploadPartConfirmed {
                uuid: job.upload_uuid.clone(),
                pix: idx,
                msg_id,
            });
            done = uploaded_bytes(&job);
            ctx.update(
                &transfer_id,
                &job.name,
                done,
                job.stored_size,
                TransferState::Active,
            );
        }

        // Manifest — the file's visibility boundary. Check the projection
        // one final time before sending: a prior attempt may have been
        // accepted while the local journal write was lost.
        let msg_id = if reconcile_upload_job(&ctx.remote.namespace(), &mut job) {
            job.manifest_msg_id.context("reconciled manifest id")?
        } else {
            let manifest = ops::file_manifest(
                job.upload_uuid.clone(),
                job.parent.clone(),
                job.name.clone(),
                job.parts.len() as i32,
                job.stored_size,
                job.started_at,
                job.encrypted,
                job.plaintext_size,
            );
            let header = wire::format(&manifest);
            let msg_id = ctx.send_op(&header).await?;
            ctx.op_applied(header, msg_id);
            msg_id
        };
        patch_upload_job(
            ctx,
            &job.upload_uuid,
            None,
            None,
            None,
            None,
            None,
            Some(msg_id),
            None,
        )
        .await?;
        ctx.journal(Command::TransferDone {
            id: transfer_id.clone(),
        });
        ctx.update(
            &transfer_id,
            &job.name,
            job.stored_size,
            job.stored_size,
            TransferState::Done,
        );
        if job.local_path != job.source_path {
            let _ = std::fs::remove_file(&job.local_path);
        }
        // Free the queue slot — renditions are best-effort background
        // sends, not part of the upload's critical path.
        drop(permit);
        Self::publish_renditions(
            ctx,
            &job.source_path,
            &job.name,
            msg_id,
            0,
            &job.upload_uuid,
            job.encrypted,
        )
        .await;
        if job.transient_source {
            let _ = std::fs::remove_file(&job.source_path);
        }
        Ok(())
    }

    pub(super) async fn send_part(
        ctx: &TransferCtx,
        job: &UploadJob,
        index: i32,
        offset: i64,
        size: i64,
    ) -> Result<i64> {
        let part_name = part_attachment_name(&job.name, index, job.parts.len() as i32);
        let session = job.parts[index as usize]
            .session
            .clone()
            .context("multipart upload session missing")?;
        let prior: i64 = job
            .parts
            .iter()
            .filter(|p| p.index != index && p.msg_id.is_some())
            .map(|p| p.size)
            .sum();
        let uploaded = {
            let tx = ctx.tx.clone();
            let cmd = ctx.cmd.clone();
            let key = job.upload_uuid.clone();
            let id = upload_transfer_id(&job.upload_uuid);
            let label = job.name.clone();
            let total = job.stored_size;
            upload_file_session(
                &ctx.remote.client,
                &job.local_path,
                offset as u64,
                part_name,
                4,
                &session,
                move |sent| {
                    let bytes = prior + sent;
                    let _ = tx.try_send(Event::Transfer(TransferUpdate {
                        id: id.clone(),
                        label: label.clone(),
                        sent: bytes,
                        total,
                        state: TransferState::Active,
                    }));
                    let _ = cmd.send(Command::UploadFileProgress {
                        key: key.clone(),
                        sent: bytes,
                        total,
                    });
                },
                chunk_checkpoint(ctx, &job.upload_uuid, index),
                Some(ctx.token.clone()),
            )
            .await?
        };
        let caption = wire::format(&ops::file_part(job.upload_uuid.clone(), index, size));
        let msg_id = ctx.remote.send_doc_op(ctx.peer, uploaded, &caption).await?;
        if msg_id <= 0 {
            anyhow::bail!("send outcome unknown (msg id 0)");
        }
        Ok(msg_id)
    }

    /// Discard an unpublished upload job. Only message ids the journal
    /// proves this client owns are deleted; uncertain/unjournaled messages
    /// are deliberately left untouched rather than deleting by guesswork.
    pub(super) async fn discard_upload_job(&mut self, uuid: &str) -> Result<()> {
        let Some(mut job) = self
            .journal
            .uploads
            .iter()
            .find(|j| j.upload_uuid == uuid)
            .cloned()
        else {
            return Ok(());
        };
        let reconciled_published = reconcile_upload_job(&self.namespace, &mut job);
        let published = job.manifest_msg_id.is_some()
            || reconciled_published
            || published_upload_msg(&self.namespace, uuid).is_some();
        if !published {
            let owned: Vec<i64> = job.parts.iter().filter_map(|p| p.msg_id).collect();
            if !owned.is_empty() {
                self.remote()?.delete_bodies(&owned).await?;
            }
        }
        if job.local_path != job.source_path {
            let _ = std::fs::remove_file(&job.local_path);
        } else if job.encrypted {
            let _ = std::fs::remove_file(encrypted_staging_path(uuid));
        }
        if job.transient_source {
            let _ = std::fs::remove_file(&job.source_path);
        }
        self.journal.uploads.retain(|j| j.upload_uuid != uuid);
        self.save_journal();
        Ok(())
    }
}

/// TDrive's `partAttachmentName`: cosmetic attachment name for part docs.
pub(super) fn part_attachment_name(original: &str, index: i32, count: i32) -> String {
    if original.is_empty() {
        return format!("part-{index:05}");
    }
    if count <= 1 {
        return original.to_string();
    }
    format!("{original}.part{index}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire;

    #[test]
    fn reconcile_marks_matching_projected_parts() {
        let uuid = "upload-1";
        let mut ns = Namespace::new();
        let part = ops::file_part(uuid, 1, 123);
        assert!(ns.apply_message(99, &wire::format(&part)));
        let mut job = UploadJob {
            upload_uuid: uuid.into(),
            channel_id: 1,
            local_path: PathBuf::new(),
            source_path: PathBuf::new(),
            name: "x".into(),
            parent: String::new(),
            stored_size: 300,
            plaintext_size: 300,
            source_size: 300,
            source_mtime_secs: 1,
            source_mtime_nanos: 1,
            encrypted: false,
            enc_salt_b64: String::new(),
            enc_header_b64: String::new(),
            paused: false,
            batch_id: String::new(),
            transient_source: false,
            parts: vec![
                PartReceipt {
                    index: 0,
                    msg_id: None,
                    size: 177,
                    session: None,
                },
                PartReceipt {
                    index: 1,
                    msg_id: None,
                    size: 123,
                    session: None,
                },
            ],
            single_session: None,
            manifest_msg_id: None,
            started_at: 1,
        };
        assert!(!reconcile_upload_job(&ns, &mut job));
        assert_eq!(job.parts[0].msg_id, None);
        assert_eq!(job.parts[1].msg_id, Some(99));
    }

    #[test]
    fn reconcile_detects_published_manifest_before_retry() {
        let uuid = "upload-2";
        let mut ns = Namespace::new();
        let manifest = ops::file_manifest(uuid, "", "big", 2, 300, 1, false, 300);
        assert!(ns.apply_message(77, &wire::format(&manifest)));
        let mut job = UploadJob {
            upload_uuid: uuid.into(),
            channel_id: 1,
            local_path: PathBuf::new(),
            source_path: PathBuf::new(),
            name: "big".into(),
            parent: String::new(),
            stored_size: 300,
            plaintext_size: 300,
            source_size: 300,
            source_mtime_secs: 1,
            source_mtime_nanos: 1,
            encrypted: false,
            enc_salt_b64: String::new(),
            enc_header_b64: String::new(),
            paused: false,
            batch_id: String::new(),
            transient_source: false,
            parts: Vec::new(),
            single_session: None,
            manifest_msg_id: None,
            started_at: 1,
        };
        assert!(reconcile_upload_job(&ns, &mut job));
        assert_eq!(job.manifest_msg_id, Some(77));
    }
}
