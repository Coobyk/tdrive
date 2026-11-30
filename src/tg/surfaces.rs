//! External surfaces — WebDAV write dispatch, FUSE mount, stream URLs.
use super::*;

impl Worker {
    /// Apply a WebDAV write through the durable mount-write ops TDrive's
    /// mount emits (dcommit/relocate/harddel/fcommit).
    pub(super) async fn dav_write(&mut self, op: VfsOp) -> Result<()> {
        ensure_mount_write_allowed(
            self.channel_kind,
            self.namespace.encfg.is_some(),
            self.master_key.lock().unwrap().is_some(),
        )?;
        match op {
            VfsOp::Mkdir { parent, name } => {
                let op = ops::folder_commit(parent, name.trim());
                self.send_and_project(&op).await
            }
            VfsOp::Delete { obj } => {
                // Mounted deletes go through the durable hard-delete flow.
                let Some(d) = self.namespace.dirent(&obj) else {
                    return Err(anyhow!("no such object"));
                };
                if d.tombstoned {
                    return Err(anyhow!("already deleted"));
                }
                // Collect body msg ids BEFORE applying — the projection
                // drops the records so ids are empty afterwards.
                let bodies = self.namespace.delete_body_msg_ids(&obj);
                let op = ops::hard_delete(&obj, d.revision);
                self.send_and_project(&op).await?;
                self.remote()?.delete_bodies(&bodies).await?;
                Ok(())
            }
            VfsOp::Move {
                obj,
                dst_parent,
                name,
            } => {
                let Some(d) = self.namespace.dirent(&obj) else {
                    return Err(anyhow!("no such object"));
                };
                if d.tombstoned {
                    return Err(anyhow!("deleted"));
                }
                let op = ops::relocate(obj, dst_parent, name, d.revision);
                self.send_and_project(&op).await
            }
            VfsOp::Put {
                parent,
                name,
                bytes,
            } => {
                // Single-body commit: upload the doc, then fcommit binds it —
                // the same two-step TDrive's writable mount performs.
                let (msg_id, stored, pt_len, encrypted) = self.mount_put(&name, bytes).await?;
                let op = ops::file_commit(parent, name, stored, encrypted, pt_len, msg_id);
                self.send_and_project(&op).await
            }
            VfsOp::Replace { obj, bytes } => {
                // freplace rebinds an existing file to fresh content —
                // TDrive's mount overwrite path.
                let Some(d) = self.namespace.dirent(&obj) else {
                    return Err(anyhow!("no such object"));
                };
                if d.tombstoned {
                    return Err(anyhow!("deleted"));
                }
                let (msg_id, stored, pt_len, encrypted) = self.mount_put("", bytes).await?;
                let op = ops::file_replace(obj, stored, encrypted, pt_len, msg_id, d.revision);
                self.send_and_project(&op).await
            }
        }
    }

    /// Upload a mount-write body and return (msg_id, stored_size,
    /// plaintext_size, encrypted). TDE1-encrypts when the vault is
    /// unlocked; the message id recovers on `Empty{id:0}` like every
    /// other op send.
    async fn mount_put(&self, name: &str, bytes: Vec<u8>) -> Result<(i64, i64, i64, bool)> {
        let pt_len = bytes.len() as i64;
        let key = *self.master_key.lock().unwrap();
        let (body, stored) = match key {
            Some(k) => {
                let ct = tokio::task::spawn_blocking(move || crypto::encrypt_bytes(&k, &bytes))
                    .await??;
                let len = ct.len() as i64;
                (ct, len)
            }
            None => (bytes, pt_len),
        };
        let mut reader = std::io::Cursor::new(&body);
        let uploaded = self
            .client()?
            .upload_stream(&mut reader, body.len(), name.to_string())
            .await?;
        let msg_id = self
            .remote()?
            .send_doc_op(self.channel()?, uploaded, "")
            .await?;
        if msg_id <= 0 {
            anyhow::bail!("send outcome unknown");
        }
        Ok((msg_id, stored, pt_len, key.is_some()))
    }

    /// Mount the drive read-write at `dir` via FUSE — TDrive's mount surface
    /// for Linux file managers. Writes emit durable mount-write ops.
    #[cfg(target_os = "linux")]
    pub(super) async fn mount_drive(&mut self, dir: PathBuf) -> Result<()> {
        let fs = fusefs::TdFs::new(
            self.remote()?,
            tokio::runtime::Handle::current(),
            self.cmd_tx.clone(),
        );
        let session = fusefs::mount(fs, &dir)?;
        self.fuse_session = Some(session);
        self.emit(Event::MountState {
            dir: Some(dir),
            error: None,
        });
        Ok(())
    }

    /// Attach the loopback DAV server as a Windows drive letter. The OS work
    /// is blocking (service control, net.exe and verification polling), so it
    /// runs off the Telegram command loop.
    #[cfg(target_os = "windows")]
    pub(super) async fn mount_drive(&mut self, target: PathBuf) -> Result<()> {
        if self.windows_mount.is_some() {
            anyhow::bail!("a Windows drive is already mounted");
        }
        dav::ensure_server(self.remote()?, self.cmd_tx.clone()).await;
        let Some(url) = dav::url() else {
            anyhow::bail!("loopback WebDAV server failed to start");
        };
        let target = target.to_string_lossy().into_owned();
        let mounted =
            tokio::task::spawn_blocking(move || crate::mountos::mount(&url, &target)).await??;
        let location = mounted.location();
        self.windows_mount = Some(mounted);
        self.emit(Event::MountState {
            dir: Some(location),
            error: None,
        });
        self.emit(Event::Status {
            message: crate::mountos::WINDOWS_MOUNT_NOTE.into(),
        });
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub(super) async fn mount_drive(&mut self, _dir: PathBuf) -> Result<()> {
        anyhow::bail!("mount is unsupported on this platform")
    }

    /// Release whichever OS mount is active. Returns whether one existed; the
    /// caller decides whether the quiet no-op case still needs an event.
    pub(super) async fn unmount_drive(&mut self) -> Result<bool> {
        #[cfg(target_os = "linux")]
        {
            return Ok(self.fuse_session.take().is_some());
        }
        #[cfg(target_os = "windows")]
        {
            let Some(mount) = self.windows_mount.clone() else {
                return Ok(false);
            };
            tokio::task::spawn_blocking(move || mount.unmount()).await??;
            self.windows_mount = None;
            return Ok(true);
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            Ok(false)
        }
    }

    /// Stream a logical file through the caller's channel in bounded plaintext chunks.
    pub(super) fn spawn_cat(
        &mut self,
        file_id: String,
        chunks: std::sync::mpsc::Sender<Result<Vec<u8>, String>>,
    ) -> Result<()> {
        let file = self
            .namespace
            .files
            .get(&file_id)
            .cloned()
            .context("file not found")?;
        if file.tombstoned {
            return Err(anyhow!("file is in trash"));
        }
        let parts = self.namespace.body_parts(&file);
        if parts.is_empty() {
            return Err(anyhow!("file body messages are missing"));
        }
        let remote = self.remote()?;
        tokio::spawn(async move {
            const CHUNK: u64 = 512 * 1024;
            let total = file.logical_size().max(0) as u64;
            let mut pos = 0u64;
            while pos < total {
                let end = (pos + CHUNK).min(total);
                let part = remote
                    .read_range(&parts, pos, end, file.encrypted)
                    .await
                    .map_err(|e| format!("{e:#}"));
                let stop = matches!(part, Err(_));
                if chunks.send(part).is_err() {
                    return;
                }
                if stop {
                    return;
                }
                pos = end;
            }
        });
        Ok(())
    }

    /// Open a tokenized stream session for a file and hand the URL to the
    /// UI — TDrive's media-service model: the URL is the capability.
    pub(super) async fn stream(&mut self, obj: &str) -> Result<()> {
        let Some(file) = self.namespace.files.get(obj).cloned() else {
            return Err(anyhow!("not a file"));
        };
        if file.encrypted && self.master_key.lock().unwrap().is_none() {
            return Err(anyhow!("unlock the drive to stream encrypted files"));
        }
        let parts = self.namespace.body_parts(&file);
        if parts.is_empty() {
            return Err(anyhow!("no body messages for this file"));
        }
        stream::ensure_server(self.remote()?).await?;
        let preview = self
            .namespace
            .renditions
            .get(obj)
            .and_then(|m| {
                m.get(wire::RENDITION_PREVIEW)
                    .or_else(|| m.get(wire::RENDITION_THUMB))
            })
            .map(|(id, r)| stream::PreviewSource {
                parts: vec![(*id, r.size)],
                stored_size: r.size,
                encrypted: r.encrypted,
            });
        let has_preview = preview.is_some();
        let name = file.name.clone();
        let url = stream::open(stream::Session::new(
            parts,
            file.logical_size(),
            file.name,
            file.encrypted,
            self.channel_id,
            obj.to_string(),
            file.upload_time,
            preview,
        ))?;
        let token = stream::token_from_url(&url).unwrap_or_default();
        let hls_url = if stream::needs_transmux(&name) {
            stream::hls_url(token).ok()
        } else {
            None
        };
        let preview_url = if has_preview {
            stream::preview_url(token).ok()
        } else {
            None
        };
        self.emit(Event::StreamUrl {
            url,
            hls_url,
            preview_url,
            mime_type: stream::mime_type(&name),
            ffmpeg_available: stream::ffmpeg_available(),
        });
        Ok(())
    }
}

/// Mount writes are enabled only for personal drives whose plaintext policy is
/// explicit: either the drive has no vault (plaintext is the format) or its
/// vault is unlocked (writes can be encrypted). Shared drives never write.
fn ensure_mount_write_allowed(
    kind: DriveKind,
    vault_configured: bool,
    unlocked: bool,
) -> Result<()> {
    if !kind.is_personal() {
        anyhow::bail!("shared drives are read-only over mounts");
    }
    if vault_configured && !unlocked {
        anyhow::bail!("unlock the drive for a read-write mount");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_write_policy_matches_drive_and_vault() {
        assert!(ensure_mount_write_allowed(DriveKind::Personal, false, false).is_ok());
        assert!(ensure_mount_write_allowed(DriveKind::Personal, true, true).is_ok());
        assert!(ensure_mount_write_allowed(DriveKind::Personal, true, false).is_err());
        assert!(ensure_mount_write_allowed(DriveKind::Shared, false, false).is_err());
        assert!(ensure_mount_write_allowed(DriveKind::Shared, true, true).is_err());
    }
}
