//! The live drive connection shared by every surface — WebDAV, FUSE, the
//! streaming server and background transfer tasks all used to thread the
//! same (client, peer, master, namespace) tuple by hand. `Remote` is that
//! tuple as a type: the cells are updated on channel switch and vault
//! lock/unlock, so mounted surfaces always follow the current drive.
//!
//! Transfer tasks snapshot `peer` at spawn instead — an upload finishes
//! on the drive it started on.

use crate::crypto::{self, MASTER_KEY_LEN};
use crate::journal::{TELEGRAM_CHUNK_BYTES, TelegramUploadSession, UploadChunkReceipt};
use crate::project::Namespace;
use anyhow::{Context, Result};
use grammers_client::Client;
use grammers_client::message::InputMessage;
use grammers_client::session::types::PeerRef;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Remote {
    pub client: Client,
    peer: Arc<Mutex<Option<PeerRef>>>,
    master: Arc<Mutex<Option<[u8; MASTER_KEY_LEN]>>>,
    ns: Arc<Mutex<Arc<Namespace>>>,
    /// Serializes op sends and enforces a minimum gap between them —
    /// every stored file is also a sendMessage call, and bursts are
    /// what earn minutes-long FLOOD_WAITs the official client never
    /// sees (it paces everything through one queued session).
    op_pace: Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
}

/// Telegram upload/download granularity for bulk transfer jobs.
pub const BODY_CHUNK: i32 = 512 * 1024;

/// Random-access range transport granularity. Streaming aligns its cache
/// blocks to this size, so one cache miss is one Telegram download pass
/// rather than two adjacent small-chunk passes.
pub const RANGE_CHUNK: i32 = 1024 * 1024;

impl Remote {
    pub fn new(
        client: Client,
        peer: Arc<Mutex<Option<PeerRef>>>,
        master: Arc<Mutex<Option<[u8; MASTER_KEY_LEN]>>>,
        ns: Arc<Mutex<Arc<Namespace>>>,
        op_pace: Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
    ) -> Self {
        Self {
            client,
            peer,
            master,
            ns,
            op_pace,
        }
    }

    /// Current drive peer.
    pub fn peer(&self) -> Result<PeerRef> {
        self.peer.lock().unwrap().context("no drive open")
    }

    pub fn master_key(&self) -> Option<[u8; MASTER_KEY_LEN]> {
        *self.master.lock().unwrap()
    }

    pub fn namespace(&self) -> Arc<Namespace> {
        self.ns.lock().unwrap().clone()
    }

    /// Take the pacing gate for a message send: serializes op sends
    /// and waits out the minimum gap since the previous one finished.
    /// Stamp the returned guard after the send completes.
    async fn pace_op(&self) -> tokio::sync::MutexGuard<'_, Option<std::time::Instant>> {
        const OP_GAP: std::time::Duration = std::time::Duration::from_millis(300);
        let last = self.op_pace.lock().await;
        if let Some(t) = *last {
            let wait = OP_GAP.saturating_sub(t.elapsed());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        last
    }

    /// Send a TDX1 op to `peer` and return the message id, recovering it
    /// by scan when grammers reports `Empty{id:0}`.
    pub async fn send_op(&self, peer: PeerRef, header: &str) -> Result<i64> {
        let mut pace = self.pace_op().await;
        let msg = self
            .client
            .send_message(peer, InputMessage::new().text(header))
            .await;
        *pace = Some(std::time::Instant::now());
        drop(pace);
        let msg = msg?;
        let id = msg.id() as i64;
        if id > 0 {
            return Ok(id);
        }
        Ok(recover_msg_id(&self.client, peer, header).await)
    }

    /// Send a file body (uploaded bytes + TDX1 caption) and return its
    /// message id, recovering it by caption scan when grammers reports
    /// `Empty{id:0}`. Single-body files and parts both bind their commit
    /// op to this id — a 0 here would corrupt the commit.
    pub async fn send_doc_op(
        &self,
        peer: PeerRef,
        uploaded: grammers_client::media::Uploaded,
        caption: &str,
    ) -> Result<i64> {
        let mut pace = self.pace_op().await;
        let msg = self
            .client
            .send_message(
                peer,
                InputMessage::new()
                    .document(uploaded)
                    .text(caption.to_string()),
            )
            .await;
        *pace = Some(std::time::Instant::now());
        drop(pace);
        let msg = msg?;
        let id = msg.id() as i64;
        if id > 0 {
            return Ok(id);
        }
        Ok(recover_msg_id(&self.client, peer, caption).await)
    }

    /// Re-send an already-uploaded Telegram document into the current drive
    /// without downloading and re-uploading its bytes. This is the fast path
    /// for media-source copies: Telegram clones the file reference server-side.
    pub async fn send_media_op(
        &self,
        peer: PeerRef,
        media: grammers_client::tl::enums::InputMedia,
        caption: &str,
    ) -> Result<i64> {
        use grammers_client::tl;
        let random_id = rand::random::<i64>();
        let mut pace = self.pace_op().await;
        let result = self
            .client
            .invoke(&tl::functions::messages::SendMedia {
                silent: false,
                background: false,
                clear_draft: false,
                noforwards: false,
                update_stickersets_order: false,
                invert_media: false,
                allow_paid_floodskip: false,
                peer: peer.into(),
                reply_to: None,
                media,
                message: caption.to_string(),
                random_id,
                reply_markup: None,
                entities: None,
                schedule_date: None,
                schedule_repeat_period: None,
                send_as: None,
                quick_reply_shortcut: None,
                effect: None,
                allow_paid_stars: None,
                suggested_post: None,
            })
            .await;
        *pace = Some(std::time::Instant::now());
        drop(pace);
        let updates = result?;
        let random_hit = match &updates {
            tl::enums::Updates::Updates(u) => u.updates.iter().find_map(|update| match update {
                tl::enums::Update::MessageId(u) if u.random_id == random_id => Some(u.id as i64),
                _ => None,
            }),
            _ => None,
        };
        if let Some(id) = random_hit.filter(|id| *id > 0) {
            return Ok(id);
        }
        // UpdateShortSentMessage carries no message id; scan the recent tail.
        Ok(recover_msg_id(&self.client, peer, caption).await)
    }

    /// Read `[start, end)` bytes from arbitrary message media (source chats,
    /// not just stored drive body documents). The message is re-fetched so its
    /// file reference is fresh, then the download starts at the aligned chunk.
    pub async fn read_media_range(
        &self,
        peer: PeerRef,
        msg_id: i64,
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>> {
        const CHUNK: u64 = BODY_CHUNK as u64;
        let msgs = self
            .client
            .get_messages_by_id(peer, &[msg_id as i32])
            .await?;
        let media = msgs
            .into_iter()
            .flatten()
            .next()
            .and_then(|m| m.media())
            .context("media missing")?;
        let skip = (start / CHUNK) as i32;
        let mut it = self
            .client
            .iter_download(&media)
            .chunk_size(CHUNK as i32)
            .skip_chunks(skip);
        let mut buf = Vec::new();
        while let Some(b) = it.next().await? {
            buf.extend_from_slice(&b);
            if skip as u64 * CHUNK + buf.len() as u64 >= end {
                break;
            }
        }
        let rel = (start % CHUNK) as usize;
        let take = (end - start) as usize;
        if rel >= buf.len() {
            return Ok(Vec::new());
        }
        Ok(buf[rel..(rel + take).min(buf.len())].to_vec())
    }

    /// Delete body messages, honoring Telegram's 100-ids-per-call cap.
    pub async fn delete_bodies(&self, ids: &[i64]) -> Result<()> {
        let peer = self.peer()?;
        for chunk in ids.chunks(100) {
            let ids: Vec<i32> = chunk.iter().map(|&m| m as i32).collect();
            self.client.delete_messages(peer, &ids).await?;
        }
        Ok(())
    }

    /// Assemble plaintext `[start, end)` from the stored body parts
    /// (`(msg_id, stored size)` pairs in read order).
    pub async fn read_range(
        &self,
        parts: &[(i64, i64)],
        start: u64,
        end: u64,
        encrypted: bool,
    ) -> Result<Vec<u8>> {
        let peer = self.peer()?;
        if encrypted {
            let key = self.master_key().context("drive locked")?;
            // The TDE1 header sits at the start of the stored stream.
            let header = self
                .stored_read(&peer, parts, 0, crypto::HEADER_LEN as u64)
                .await?;
            let dec = crypto::RangeDecryptor::new(&key, &header)?;
            let (cs, ce) = dec.ct_range(start, end);
            let ct = self.stored_read(&peer, parts, cs, ce).await?;
            return dec.decrypt_range(start, end, &ct);
        }
        self.stored_read(&peer, parts, start, end).await
    }

    /// Concatenate `[start, end)` from the stored stream spanning parts.
    async fn stored_read(
        &self,
        peer: &PeerRef,
        parts: &[(i64, i64)],
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut base = 0u64;
        for (msg_id, size) in parts {
            let lo = base;
            let hi = base + *size as u64;
            base = hi;
            if start >= hi || end <= lo {
                continue;
            }
            let seg = self
                .part_read(peer, *msg_id, start.max(lo) - lo, end.min(hi) - lo)
                .await?;
            out.extend_from_slice(&seg);
        }
        Ok(out)
    }

    /// Fetch `[start, end)` bytes of one stored message body via
    /// chunk-aligned downloads (`skip_chunks` only skips whole chunks).
    async fn part_read(
        &self,
        peer: &PeerRef,
        msg_id: i64,
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>> {
        const CHUNK: u64 = RANGE_CHUNK as u64;
        let msgs = self
            .client
            .get_messages_by_id(*peer, &[msg_id as i32])
            .await?;
        let media = msgs
            .into_iter()
            .flatten()
            .next()
            .and_then(|m| m.media())
            .context("body missing")?;
        let skip = (start / CHUNK) as i32;
        let mut it = self
            .client
            .iter_download(&media)
            .chunk_size(CHUNK as i32)
            .skip_chunks(skip);
        let mut buf = Vec::new();
        while let Some(b) = it.next().await? {
            buf.extend_from_slice(&b);
            if skip as u64 * CHUNK + buf.len() as u64 >= end {
                break;
            }
        }
        let rel = (start % CHUNK) as usize;
        let take = (end - start) as usize;
        // A body shorter than its declared size must not panic — the
        // slice would otherwise kill the FUSE dispatch thread.
        if rel >= buf.len() {
            return Ok(Vec::new());
        }
        Ok(buf[rel..(rel + take).min(buf.len())].to_vec())
    }
}

/// Recover the real message id after `send_message` reports `Empty{id:0}`
/// — the op reached the channel, so the newest message carrying our exact
/// text is the one just sent. Returns 0 when recovery fails.
async fn recover_msg_id(client: &Client, peer: PeerRef, header: &str) -> i64 {
    let mut iter = client.iter_messages(peer);
    for _ in 0..20 {
        let m = match iter.next().await {
            Ok(Some(m)) => m,
            _ => break,
        };
        // Empty caption can't be matched on text — the newest message is
        // the one just sent.
        if header.is_empty() || m.text() == header {
            return m.id() as i64;
        }
    }
    0
}

/// Parallel chunked upload — grammers' `upload_stream` only fans out
/// above its 10MB BIG_FILE threshold, so every smaller file pays one
/// 512KB SaveFilePart per RTT, which is a crawl on mobile links. This
/// runs `workers` parallel part uploads for any size (small files just
/// have few parts) and returns the same `Uploaded` `send_message`
/// accepts. Flood-wait retries ride on `client.invoke`'s RetryPolicy.
///
/// Chunks are read per-part via seek+take on one `tokio::fs::File` per
/// worker — the drive's resumable-part boundary (offset) is preserved
/// so TDX1 parts map 1:1 onto Telegram files as before.

pub type UploadIoFuture<T> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>> + Send>>;
pub type SavePartHook = Arc<dyn Fn(i32, Vec<u8>) -> UploadIoFuture<bool> + Send + Sync>;
pub type CheckpointHook = Arc<dyn Fn(UploadChunkReceipt) -> UploadIoFuture<()> + Send + Sync>;

const BIG_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// MD5 required by Telegram's small-file `InputFile` constructor.
async fn md5_file_range(path: &std::path::Path, offset: u64, size: u64) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut f = tokio::fs::File::open(path).await?;
    f.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut take = f.take(size);
    let mut ctx = md5::Context::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = take.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        ctx.consume(&buf[..n]);
    }
    Ok(format!("{:x}", ctx.finalize()))
}

/// Create a fresh Telegram upload session for `[offset, offset + size)`.
/// The returned id/md5 must be journaled before the first chunk is sent;
/// chunk receipts are meaningless without them after a restart.
pub async fn new_upload_session(
    path: &std::path::Path,
    offset: u64,
    size: u64,
) -> Result<TelegramUploadSession> {
    let big = size > BIG_FILE_BYTES;
    let md5_checksum = if big {
        String::new()
    } else {
        md5_file_range(path, offset, size).await?
    };
    Ok(TelegramUploadSession::new(
        rand::random(),
        size as i64,
        big,
        md5_checksum,
    ))
}

/// Upload every missing chunk in `session` through caller-supplied I/O
/// hooks. This is the testable core of the resumable uploader: `save_part`
/// is the network operation, while `checkpoint` is awaited only after the
/// server accepts a chunk and must durably record that receipt before the
/// uploader advances. Already accepted indexes are skipped exactly, so a
/// resume starts at the first missing 512 KiB chunk rather than at zero.
pub async fn upload_chunked(
    path: &std::path::Path,
    offset: u64,
    session: &TelegramUploadSession,
    workers: usize,
    progress: impl Fn(i64) + Send + Sync + 'static,
    checkpoint: CheckpointHook,
    save_part: SavePartHook,
    cancel: Option<tokio_util::sync::CancellationToken>,
) -> Result<()> {
    use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let total_parts = session.total_parts;
    anyhow::ensure!(total_parts > 0, "empty upload session");
    anyhow::ensure!(
        session.size >= 0 && session.size as u64 % u64::MAX == session.size as u64,
        "invalid upload session size"
    );
    let accepted = session.accepted_indexes();
    for receipt in &session.accepted {
        anyhow::ensure!(
            receipt.offset == session.expected_offset(receipt.index)
                && receipt.len == session.expected_len(receipt.index),
            "corrupt upload chunk receipt {}",
            receipt.index
        );
    }
    if accepted.len() == total_parts as usize {
        progress(session.size);
        return Ok(());
    }

    let next = Arc::new(AtomicU32::new(0));
    let sent = Arc::new(AtomicI64::new(session.accepted_bytes()));
    let progress = Arc::new(progress);
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..workers.max(1).min(total_parts as usize) {
        let path = path.to_path_buf();
        let session = session.clone();
        let (next, sent, progress) = (next.clone(), sent.clone(), progress.clone());
        let (checkpoint, save_part) = (checkpoint.clone(), save_part.clone());
        let accepted = accepted.clone();
        let token = cancel.clone();
        set.spawn(async move {
            let mut file = tokio::fs::File::open(&path).await?;
            loop {
                if token.as_ref().is_some_and(|t| t.is_cancelled()) {
                    anyhow::bail!("upload cancelled");
                }
                let part = next.fetch_add(1, Ordering::Relaxed) as i32;
                if part >= total_parts {
                    return Ok(());
                }
                if accepted.contains(&part) {
                    continue;
                }
                let pos = offset + part as u64 * TELEGRAM_CHUNK_BYTES as u64;
                let len = session.expected_len(part);
                anyhow::ensure!(len > 0, "invalid upload chunk {part}");
                file.seek(std::io::SeekFrom::Start(pos)).await?;
                let mut bytes = vec![0u8; len as usize];
                file.read_exact(&mut bytes).await?;
                let receipt = session.receipt_for(part, &bytes)?;
                if !save_part(part, bytes).await? {
                    anyhow::bail!("server failed to store uploaded part {part}");
                }
                checkpoint(receipt).await?;
                progress(sent.fetch_add(len, Ordering::Relaxed) + len);
            }
        });
    }
    while let Some(res) = set.join_next().await {
        res??;
    }
    Ok(())
}

/// Upload `session`'s missing chunks to Telegram and return the `Uploaded`
/// handle `send_message` consumes. The caller owns journaling: create the
/// session and persist it before calling this, and persist every checkpoint
/// in the supplied hook before allowing it to resolve.
pub async fn upload_file_session(
    client: &Client,
    path: &std::path::Path,
    offset: u64,
    name: String,
    workers: usize,
    session: &TelegramUploadSession,
    progress: impl Fn(i64) + Send + Sync + 'static,
    checkpoint: CheckpointHook,
    cancel: Option<tokio_util::sync::CancellationToken>,
) -> Result<grammers_client::media::Uploaded> {
    use grammers_client::tl;

    let client_for_save = client.clone();
    let big = session.big;
    let total_parts = session.total_parts;
    let file_id = session.file_id;
    let save_part: SavePartHook = Arc::new(move |part, bytes| {
        let client = client_for_save.clone();
        Box::pin(async move {
            // tdesktop's uploader spaces part requests ~250ms apart per
            // session (kUploadRequestInterval) — the rate cap that keeps
            // saveFilePart out of the flood limiter.
            let t0 = std::time::Instant::now();
            let ok: bool = if big {
                client
                    .invoke(&tl::functions::upload::SaveBigFilePart {
                        file_id,
                        file_part: part,
                        file_total_parts: total_parts,
                        bytes,
                    })
                    .await?
            } else {
                client
                    .invoke(&tl::functions::upload::SaveFilePart {
                        file_id,
                        file_part: part,
                        bytes,
                    })
                    .await?
            };
            let rest = std::time::Duration::from_millis(250).saturating_sub(t0.elapsed());
            if !rest.is_zero() {
                tokio::time::sleep(rest).await;
            }
            Ok(ok)
        })
    });
    upload_chunked(
        path, offset, session, workers, progress, checkpoint, save_part, cancel,
    )
    .await?;

    let raw: tl::enums::InputFile = if session.big {
        tl::types::InputFileBig {
            id: session.file_id,
            parts: session.total_parts,
            name,
        }
        .into()
    } else {
        tl::types::InputFile {
            id: session.file_id,
            parts: session.total_parts,
            name,
            md5_checksum: session.md5_checksum.clone(),
        }
        .into()
    };
    Ok(grammers_client::media::Uploaded::from_raw(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn noop_checkpoint() -> CheckpointHook {
        Arc::new(|_| Box::pin(async { Ok(()) }))
    }

    #[tokio::test]
    async fn chunked_upload_resumes_only_missing_parts() {
        let dir = std::env::temp_dir().join(format!("upload-resume-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("body.bin");
        let size = TELEGRAM_CHUNK_BYTES + 137;
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let session = TelegramUploadSession::new(77, size, false, "md5".into());
        let fail = Arc::new(AtomicBool::new(true));
        let checkpoints = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cp = checkpoints.clone();
        let checkpoint: CheckpointHook = Arc::new(move |receipt| {
            let cp = cp.clone();
            Box::pin(async move {
                cp.lock().unwrap().push(receipt);
                Ok(())
            })
        });
        let fail_save = fail.clone();
        let save: SavePartHook = Arc::new(move |part, _bytes| {
            let fail = fail_save.clone();
            Box::pin(async move {
                if part == 1 && fail.swap(false, Ordering::SeqCst) {
                    anyhow::bail!("injected network failure");
                }
                Ok(true)
            })
        });
        let progress_values = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pv = progress_values.clone();
        let err = upload_chunked(
            &path,
            0,
            &session,
            1,
            move |sent| pv.lock().unwrap().push(sent),
            checkpoint,
            save,
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("injected"));
        let first_receipts = checkpoints.lock().unwrap().clone();
        assert_eq!(first_receipts.len(), 1);
        assert_eq!(first_receipts[0].index, 0);

        let mut resumed = TelegramUploadSession::new(77, size, false, "md5".into());
        assert!(resumed.record(first_receipts[0].clone()));
        let verification = resumed.verify_accepted(&path, 0).unwrap();
        assert_eq!(verification.verified, 1);
        assert_eq!(verification.dropped, 0);

        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls2 = calls.clone();
        let save: SavePartHook = Arc::new(move |part, bytes| {
            let calls = calls2.clone();
            Box::pin(async move {
                calls.lock().unwrap().push((part, bytes.len()));
                Ok(true)
            })
        });
        let pv = progress_values.clone();
        upload_chunked(
            &path,
            0,
            &resumed,
            1,
            move |sent| pv.lock().unwrap().push(sent),
            noop_checkpoint(),
            save,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            &[(
                1,
                (TELEGRAM_CHUNK_BYTES + 137 - TELEGRAM_CHUNK_BYTES) as usize
            )]
        );
        assert_eq!(*progress_values.lock().unwrap().last().unwrap(), size);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn chunked_upload_checkpoint_failure_stops_progress() {
        let dir = std::env::temp_dir().join(format!("upload-resume-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("body.bin");
        std::fs::write(&path, vec![1u8; 1024]).unwrap();
        let session = TelegramUploadSession::new(78, 1024, false, "md5".into());
        let checkpoint: CheckpointHook =
            Arc::new(|_| Box::pin(async { anyhow::bail!("journal write failed") }));
        let save: SavePartHook = Arc::new(|_, _| Box::pin(async { Ok(true) }));
        let err = upload_chunked(&path, 0, &session, 1, |_| {}, checkpoint, save, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("journal write failed"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
