//! Archive extraction imports — bridges the pure archive planner/executor
//! to TDrive's op stream and journaled upload engine.

use crate::archive::{
    self, ArchiveImportMode, FileCollisionPolicy, FolderCollisionPolicy, ImportCompletionStatus,
    ImportExecutionSummary, ImportFailure, ImportPhase, ImportProgressUpdate, ImportSink,
    ImportSinkError,
};
use crate::journal::{PartReceipt, UploadJob, source_identity};
use crate::ops;
use std::path::{Path, PathBuf};

use super::*;

/// Upload sink backed by the live Telegram worker context. Folder creation
/// is an op send; files go through the same single/multipart upload state
/// machines as user-initiated uploads, including encryption staging and
/// multipart journal confirmation.
struct TelegramImportSink {
    ctx: TransferCtx,
    encrypted: bool,
}

impl ImportSink for TelegramImportSink {
    fn is_cancelled(&self) -> bool {
        self.ctx.token.is_cancelled()
    }

    fn create_folder(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> impl std::future::Future<Output = Result<(), ImportSinkError>> + Send {
        let ctx = self.ctx.clone();
        let header = wire::format(&ops::mkdir_with_id(
            id.to_string(),
            parent.to_string(),
            name.to_string(),
        ));
        async move {
            if ctx.token.is_cancelled() {
                return Err(ImportSinkError::canceled());
            }
            let msg_id = ctx.send_op(&header).await.map_err(|e| {
                if ctx.token.is_cancelled() {
                    ImportSinkError::canceled()
                } else {
                    ImportSinkError::new(format!("{e:#}"), "telegram", true)
                }
            })?;
            ctx.op_applied(header, msg_id);
            Ok(())
        }
    }

    fn upload_file(
        &mut self,
        path: &Path,
        parent: &str,
        name: &str,
        _label: &str,
    ) -> impl std::future::Future<Output = Result<(), ImportSinkError>> + Send {
        let ctx = self.ctx.clone();
        let path = path.to_path_buf();
        let parent = parent.to_string();
        let name = name.to_string();
        let encrypted = self.encrypted;
        async move {
            if ctx.token.is_cancelled() {
                return Err(ImportSinkError::canceled());
            }
            let plaintext_size = std::fs::metadata(&path)
                .map(|m| m.len() as i64)
                .map_err(anyhow::Error::from)
                .map_err(|e| ImportSinkError::new(format!("{e:#}"), "local_io", false))?;
            if plaintext_size > LARGE_FILE_MAX_BYTES {
                return Err(ImportSinkError::new(
                    "file exceeds the maximum upload size",
                    "oversize",
                    false,
                ));
            }
            let key = uuid::Uuid::new_v4().to_string();
            let stored_size = if encrypted {
                crypto::ciphertext_size(plaintext_size as u64) as i64
            } else {
                plaintext_size
            };
            let multipart = stored_size > MAX_PART_BYTES;
            let parts = if multipart {
                let part_count = (stored_size + MAX_PART_BYTES - 1) / MAX_PART_BYTES;
                if part_count as usize > MAX_PARTS {
                    return Err(ImportSinkError::new(
                        format!("file would exceed the {MAX_PARTS} part limit"),
                        "part_limit",
                        false,
                    ));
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
            let (source_size, source_mtime_secs, source_mtime_nanos) = source_identity(&path);
            let job = UploadJob {
                upload_uuid: key,
                channel_id: ctx.peer.id.bare_id_unchecked(),
                local_path: path.clone(),
                source_path: path.clone(),
                name: name.clone(),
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
                batch_id: String::new(),
                transient_source: false,
                parts,
                single_session: None,
                manifest_msg_id: None,
                started_at: ops::unix_now(),
            };
            ctx.journal(Command::UploadJobStarted { job: job.clone() });
            let result = if job.is_multipart() {
                Worker::run_upload_task(&ctx, job).await
            } else {
                Worker::run_single_upload_task(&ctx, job).await
            };
            result.map_err(|e| {
                if ctx.token.is_cancelled() {
                    ImportSinkError::canceled()
                } else {
                    ImportSinkError::new(format!("{e:#}"), "upload", true)
                }
            })
        }
    }
}

impl Worker {
    pub(super) fn plan_import(
        &self,
        id: String,
        paths: Vec<PathBuf>,
        parent: String,
        extract_archives: bool,
    ) -> Result<()> {
        let encrypted = self.master_key.lock().unwrap().is_some();
        let namespace = (*self.namespace).clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                archive::plan_import(&paths, extract_archives, encrypted, &namespace, &parent)
            })
            .await;
            match result {
                Ok(plan) => {
                    let _ = tx.try_send(Event::ImportPlan { id, plan });
                }
                Err(e) => {
                    let _ = tx.try_send(Event::Error {
                        context: "import",
                        message: format!("planning task failed: {e}"),
                    });
                }
            }
        });
        Ok(())
    }

    /// Import an archive either as one opaque file or by extracting it into
    /// bounded staging and recreating its tree as real TDrive folders/files.
    pub(super) async fn import_archive(
        &mut self,
        path: PathBuf,
        parent: String,
        mode: ArchiveImportMode,
        folder_policy: FolderCollisionPolicy,
        file_policy: FileCollisionPolicy,
    ) -> Result<()> {
        if mode == ArchiveImportMode::UploadAsIs {
            return self.upload(path, parent).await;
        }
        archive::detect_archive_format(&path)?;
        let import_id = uuid::Uuid::new_v4().to_string();
        let transfer_id = format!("imp:{import_id}");
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive".into());
        // Collision analysis is inherently a snapshot; entries created by
        // this import itself are tracked by the executor even as concurrent
        // user operations continue to land in the live namespace.
        let namespace = (*self.namespace).clone();
        let label2 = label.clone();
        let transfer_id2 = transfer_id.clone();
        self.spawn_cancellable(&transfer_id, &label, move |ctx| async move {
            Self::run_import_archive_task(
                &ctx,
                path,
                parent,
                folder_policy,
                file_policy,
                namespace,
                import_id,
                transfer_id2,
                label2,
            )
            .await
        })
    }

    async fn run_import_archive_task(
        ctx: &TransferCtx,
        path: PathBuf,
        parent: String,
        folder_policy: FolderCollisionPolicy,
        file_policy: FileCollisionPolicy,
        namespace: Namespace,
        import_id: String,
        transfer_id: String,
        label: String,
    ) -> Result<()> {
        ctx.update(&transfer_id, &label, 0, 0, TransferState::Active);
        ctx.emit(Event::ImportProgress(ImportProgressUpdate {
            id: import_id.clone(),
            phase: ImportPhase::Extracting,
            total_files: 0,
            completed_files: 0,
            failed_files: 0,
            skipped_files: 0,
            total_bytes: 0,
            completed_bytes: 0,
            active_file: None,
        }));

        let encrypted = ctx.remote.master_key().is_some();
        let staging_parent = config::staging_dir().unwrap_or_else(|_| std::env::temp_dir());
        let archive_path = path.clone();
        let token = ctx.token.clone();
        let extraction = tokio::task::spawn_blocking(move || {
            archive::extract_archive_to_staging_with_cancel(
                &archive_path,
                &staging_parent,
                encrypted,
                move || token.is_cancelled(),
            )
        })
        .await?;
        let extraction = match extraction {
            Ok(extraction) => extraction,
            Err(e) => {
                return Self::import_archive_file_fallback(
                    ctx,
                    path,
                    parent,
                    encrypted,
                    import_id,
                    transfer_id,
                    label,
                    e,
                )
                .await;
            }
        };
        if ctx.token.is_cancelled() {
            let _ = std::fs::remove_dir_all(&extraction.dir);
            return Err(anyhow!("import cancelled"));
        }

        let extraction_dir = extraction.dir.clone();
        let top_name = archive::archive_folder_name(&path);
        let mut sink = TelegramImportSink {
            ctx: ctx.clone(),
            encrypted,
        };
        let progress_ctx = ctx.clone();
        let progress_id = transfer_id.clone();
        let progress_label = label.clone();
        let outcome = archive::execute_folder_import(
            &extraction.dir,
            &top_name,
            &parent,
            encrypted,
            folder_policy,
            file_policy,
            &namespace,
            &mut sink,
            |update| {
                let state = match update.phase {
                    ImportPhase::Completed => TransferState::Done,
                    ImportPhase::Failed => TransferState::Failed,
                    _ => TransferState::Active,
                };
                progress_ctx.update(
                    &progress_id,
                    &progress_label,
                    update.completed_bytes,
                    update.total_bytes,
                    state,
                );
                progress_ctx.emit(Event::ImportProgress(update));
            },
            &import_id,
        )
        .await;

        let _ = std::fs::remove_dir_all(&extraction_dir);
        match outcome {
            Ok(mut summary) => {
                summary.empty += extraction.empty;
                summary.oversize += extraction.oversize;
                summary.ignored += extraction.ignored;
                let failed = summary.status != ImportCompletionStatus::Done;
                ctx.emit(Event::ImportFinished(summary.clone()));
                if failed {
                    ctx.update(
                        &transfer_id,
                        &label,
                        summary.bytes_uploaded,
                        summary.total_bytes,
                        TransferState::Failed,
                    );
                }
                // Successful/canceled import tasks do not otherwise emit a
                // worker-bound completion command; this releases their cancel
                // registration without touching upload/download journals.
                ctx.journal(Command::TransferDone {
                    id: transfer_id.clone(),
                });
                if summary.status == ImportCompletionStatus::Canceled {
                    return Err(anyhow!("import cancelled"));
                }
                Ok(())
            }
            Err(e) => {
                let mut summary = ImportExecutionSummary::new(import_id);
                summary.status = ImportCompletionStatus::Failed;
                summary.error_count = 1;
                summary.errors.push(format!("{e:#}"));
                ctx.emit(Event::ImportFinished(summary));
                Err(e)
            }
        }
    }

    async fn import_archive_file_fallback(
        ctx: &TransferCtx,
        path: PathBuf,
        parent: String,
        encrypted: bool,
        import_id: String,
        transfer_id: String,
        label: String,
        extract_error: anyhow::Error,
    ) -> Result<()> {
        if ctx.token.is_cancelled() {
            return Err(anyhow!("import cancelled"));
        }
        let mut summary = ImportExecutionSummary::new(import_id.clone());
        summary.error_count = 1;
        summary.errors.push(format!(
            "extract failed, uploading as a file: {extract_error:#}"
        ));
        let size = std::fs::metadata(&path)
            .with_context(|| format!("stat {}", path.display()))?
            .len() as i64;
        summary.total_bytes = size;
        if size == 0 && !encrypted {
            summary.empty = 1;
            summary.files_skipped = 1;
        } else if size > LARGE_FILE_MAX_BYTES {
            summary.oversize = 1;
            summary.files_skipped = 1;
        } else {
            ctx.emit(Event::ImportProgress(ImportProgressUpdate {
                id: import_id.clone(),
                phase: ImportPhase::Uploading,
                total_files: 1,
                completed_files: 0,
                failed_files: 0,
                skipped_files: 0,
                total_bytes: size,
                completed_bytes: 0,
                active_file: Some(label.clone()),
            }));
            let mut sink = TelegramImportSink {
                ctx: ctx.clone(),
                encrypted,
            };
            match sink.upload_file(&path, &parent, &label, &label).await {
                Ok(()) => {
                    summary.files_uploaded = 1;
                    summary.bytes_uploaded = size;
                }
                Err(e) => {
                    let canceled = e.code == "canceled";
                    summary.status = if canceled {
                        ImportCompletionStatus::Canceled
                    } else {
                        ImportCompletionStatus::Failed
                    };
                    summary.files_failed = 1;
                    summary.error_count += 1;
                    if summary.errors.len() < archive::MAX_IMPORT_ERROR_DETAILS {
                        summary.errors.push(format!("{label}: {}", e.message));
                    }
                    if summary.failures.len() < archive::MAX_IMPORT_ERROR_DETAILS {
                        summary.failures.push(ImportFailure {
                            path: label.clone(),
                            message: e.message,
                            code: e.code,
                            retryable: e.retryable,
                        });
                    }
                }
            }
        }
        let state = if summary.status == ImportCompletionStatus::Done {
            TransferState::Done
        } else {
            TransferState::Failed
        };
        ctx.update(
            &transfer_id,
            &label,
            summary.bytes_uploaded,
            summary.total_bytes,
            state,
        );
        ctx.emit(Event::ImportProgress(ImportProgressUpdate {
            id: import_id,
            phase: if summary.status == ImportCompletionStatus::Done {
                ImportPhase::Completed
            } else {
                ImportPhase::Failed
            },
            total_files: 1,
            completed_files: summary.files_uploaded,
            failed_files: summary.files_failed,
            skipped_files: summary.files_skipped,
            total_bytes: summary.total_bytes,
            completed_bytes: summary.bytes_uploaded,
            active_file: None,
        }));
        let canceled = summary.status == ImportCompletionStatus::Canceled;
        ctx.emit(Event::ImportFinished(summary));
        ctx.journal(Command::TransferDone {
            id: transfer_id.clone(),
        });
        if canceled {
            return Err(anyhow!("import cancelled"));
        }
        Ok(())
    }
}
