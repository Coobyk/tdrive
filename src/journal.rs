//! Transfer journal — persists resumable upload/download progress.
//!
//! Upload jobs key on the TDX1 `u=` upload uuid. Multipart jobs record the
//! Telegram message id assigned to each accepted part; every upload body
//! (single-file bodies and each multipart part) also carries its MTProto
//! upload session id and chunk receipts so a restart can skip exactly the
//! chunks Telegram already acknowledged. Download jobs track confirmed
//! 512 KiB blocks already written to the destination.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Telegram's upload/download chunk granularity. Resume offsets are only
/// durable at this boundary because `saveFilePart` is the atomic unit.
pub const TELEGRAM_CHUNK_BYTES: i64 = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadChunkReceipt {
    /// MTProto file part index inside one Telegram upload session.
    pub index: i32,
    /// Byte offset relative to the start of the uploaded byte range.
    pub offset: i64,
    pub len: i64,
    /// SHA-256 of the exact bytes Telegram acknowledged, hex encoded.
    pub sha256: String,
}

impl UploadChunkReceipt {
    pub fn matches_bytes(&self, bytes: &[u8]) -> bool {
        use sha2::Digest;
        bytes.len() as i64 == self.len && hex::encode(sha2::Sha256::digest(bytes)) == self.sha256
    }
}

/// Durable state of one MTProto upload session. Telegram gives no API to
/// enumerate parts already stored under `file_id`, so receipts are written
/// only after `saveFilePart`/`saveBigFilePart` returns success and are
/// re-verified against the local byte stream before being reused.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramUploadSession {
    pub file_id: i64,
    /// Bytes in this uploaded range (a whole single body or one TDX1 part).
    pub size: i64,
    pub total_parts: i32,
    pub big: bool,
    #[serde(default)]
    pub md5_checksum: String,
    #[serde(default)]
    pub accepted: Vec<UploadChunkReceipt>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionVerification {
    pub verified: usize,
    pub dropped: usize,
}

impl TelegramUploadSession {
    pub fn new(file_id: i64, size: i64, big: bool, md5_checksum: String) -> Self {
        let total_parts = ((size + TELEGRAM_CHUNK_BYTES - 1) / TELEGRAM_CHUNK_BYTES) as i32;
        Self {
            file_id,
            size,
            total_parts,
            big,
            md5_checksum,
            accepted: Vec::new(),
        }
    }

    pub fn expected_offset(&self, index: i32) -> i64 {
        index as i64 * TELEGRAM_CHUNK_BYTES
    }

    pub fn expected_len(&self, index: i32) -> i64 {
        if index < 0 || index >= self.total_parts {
            return 0;
        }
        (self.size - self.expected_offset(index)).min(TELEGRAM_CHUNK_BYTES)
    }

    pub fn receipt_for(&self, index: i32, bytes: &[u8]) -> Result<UploadChunkReceipt> {
        use sha2::Digest;
        let offset = self.expected_offset(index);
        let len = self.expected_len(index);
        anyhow::ensure!(
            len > 0 && bytes.len() as i64 == len,
            "upload chunk {index} length mismatch"
        );
        Ok(UploadChunkReceipt {
            index,
            offset,
            len,
            sha256: hex::encode(sha2::Sha256::digest(bytes)),
        })
    }

    /// Record a server-acknowledged chunk. Duplicate acknowledgements of
    /// identical bytes are idempotent; conflicting receipts are rejected so
    /// a changed input can never silently merge two ciphertext streams.
    pub fn record(&mut self, receipt: UploadChunkReceipt) -> bool {
        if receipt.index < 0
            || receipt.index >= self.total_parts
            || receipt.offset != self.expected_offset(receipt.index)
            || receipt.len != self.expected_len(receipt.index)
        {
            return false;
        }
        if let Some(existing) = self.accepted.iter().find(|r| r.index == receipt.index) {
            return existing == &receipt;
        }
        self.accepted.push(receipt);
        self.accepted.sort_by_key(|r| r.index);
        true
    }

    pub fn accepted_bytes(&self) -> i64 {
        self.accepted.iter().map(|r| r.len).sum()
    }

    pub fn is_complete(&self) -> bool {
        self.accepted.len() == self.total_parts.max(0) as usize
    }

    pub fn accepted_indexes(&self) -> std::collections::BTreeSet<i32> {
        self.accepted.iter().map(|r| r.index).collect()
    }

    /// Re-hash every accepted chunk from the local byte stream before it is
    /// reused. Matching chunks remain reusable; mismatches are dropped and
    /// will be uploaded again. This is the strongest possible validation of
    /// an in-progress Telegram upload — the server acknowledges parts but
    /// does not expose a readback/listing API for them.
    pub fn verify_accepted(
        &mut self,
        path: &Path,
        base_offset: u64,
    ) -> Result<SessionVerification> {
        let mut file = std::fs::File::open(path)?;
        let mut kept = Vec::with_capacity(self.accepted.len());
        let mut out = SessionVerification::default();
        for receipt in std::mem::take(&mut self.accepted) {
            let mut bytes = vec![0u8; receipt.len.max(0) as usize];
            let valid = receipt.len == self.expected_len(receipt.index)
                && receipt.offset == self.expected_offset(receipt.index)
                && file
                    .seek(SeekFrom::Start(base_offset + receipt.offset as u64))
                    .and_then(|_| file.read_exact(&mut bytes))
                    .is_ok()
                && receipt.matches_bytes(&bytes);
            if valid {
                out.verified += 1;
                kept.push(receipt);
            } else {
                out.dropped += 1;
            }
        }
        self.accepted = kept;
        Ok(out)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartReceipt {
    pub index: i32,
    /// Telegram message id assigned when this part was accepted.
    pub msg_id: Option<i64>,
    pub size: i64,
    /// MTProto session for this TDX1 part's byte range.
    #[serde(default)]
    pub session: Option<TelegramUploadSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadJob {
    pub upload_uuid: String,
    pub channel_id: i64,
    pub local_path: PathBuf,
    /// Original plaintext source — needed to re-encrypt on resume.
    #[serde(default)]
    pub source_path: PathBuf,
    pub name: String,
    pub parent: String,
    pub stored_size: i64,
    #[serde(default)]
    pub plaintext_size: i64,
    /// Plaintext source length at queue time. Kept separate from
    /// `plaintext_size` so legacy rows can migrate their interpretation.
    #[serde(default)]
    pub source_size: i64,
    /// Source modification time at queue time, seconds/nanoseconds since
    /// the Unix epoch. A mismatch means the bytes on disk are not the bytes
    /// the remote chunk receipts describe.
    #[serde(default)]
    pub source_mtime_secs: i64,
    #[serde(default)]
    pub source_mtime_nanos: u32,
    #[serde(default)]
    pub encrypted: bool,
    /// TDE1 file salt and full serialized header. The header is local-only
    /// state; the vault master key is never written to the journal.
    #[serde(default)]
    pub enc_salt_b64: String,
    #[serde(default)]
    pub enc_header_b64: String,
    /// Durable pause bit — paused jobs stay in the journal across restarts
    /// instead of either disappearing or resuming unexpectedly.
    #[serde(default)]
    pub paused: bool,
    /// Owning upload batch for process-session aggregate/failure reporting.
    #[serde(default)]
    pub batch_id: String,
    /// Source bytes are a transfer-owned temporary download (currently a
    /// source-copy staging file) rather than a user-managed local file. They
    /// are removed when the upload is definitely finished or discarded.
    #[serde(default)]
    pub transient_source: bool,
    /// TDX1 part receipts for multipart jobs. Empty for single-body files.
    pub parts: Vec<PartReceipt>,
    /// MTProto session for a single-body file.
    #[serde(default)]
    pub single_session: Option<TelegramUploadSession>,
    /// Set once the file's visibility op was accepted — the manifest for
    /// multipart files, the `f` document message for single-body files.
    pub manifest_msg_id: Option<i64>,
    pub started_at: i64,
}

impl UploadJob {
    pub fn is_multipart(&self) -> bool {
        !self.parts.is_empty()
    }

    pub fn pending_parts(&self) -> Vec<i32> {
        self.parts
            .iter()
            .filter(|p| p.msg_id.is_none())
            .map(|p| p.index)
            .collect()
    }

    pub fn logical_source_size(&self) -> i64 {
        if self.source_size > 0 {
            self.source_size
        } else if self.plaintext_size > 0 {
            self.plaintext_size
        } else if !self.encrypted {
            self.stored_size
        } else {
            0
        }
    }

    /// Verify that the plaintext source is the same file incarnation the
    /// job was created for. Legacy rows have no mtime; for those, size is
    /// the only identity evidence available.
    pub fn source_identity_matches(&self) -> bool {
        let Ok(meta) = std::fs::metadata(&self.source_path) else {
            return false;
        };
        if !meta.is_file() || meta.len() as i64 != self.logical_source_size() {
            return false;
        }
        if self.source_mtime_secs == 0 && self.source_mtime_nanos == 0 {
            return true;
        }
        let Ok(mtime) = meta.modified() else {
            return false;
        };
        let (secs, nanos) = system_time_parts(mtime);
        secs == self.source_mtime_secs && nanos == self.source_mtime_nanos
    }
}

pub fn system_time_parts(t: std::time::SystemTime) -> (i64, u32) {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(_) => (0, 0),
    }
}

pub fn source_identity(path: &Path) -> (i64, i64, u32) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0, 0);
    };
    let (secs, nanos) = meta.modified().map(system_time_parts).unwrap_or((0, 0));
    (meta.len() as i64, secs, nanos)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadJob {
    pub channel_id: i64,
    /// `f:` object id of the file.
    pub file_id: String,
    pub name: String,
    /// Ordered body message ids (single body or multipart parts).
    pub body_msg_ids: Vec<i64>,
    pub total_size: i64,
    pub dest: PathBuf,
    /// Blocks confirmed (flushed) so far, 512 KiB each.
    pub confirmed_bytes: i64,
    /// Ciphertext staged on disk; decrypted to `dest` when complete.
    #[serde(default)]
    pub encrypted: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Journal {
    #[serde(default)]
    pub uploads: Vec<UploadJob>,
    #[serde(default)]
    pub downloads: Vec<DownloadJob>,
    /// Photo-backup ledger: paths already uploaded by the watcher.
    #[serde(default)]
    pub backup_seen: std::collections::HashSet<String>,
    /// Watched backup directory, if any.
    #[serde(default)]
    pub backup_dir: Option<PathBuf>,
    /// Folder sync pairs: local dir → remote folder id. New local
    /// files upload to the paired folder on each tick (top-level
    /// files only — the same ledger as photo backup).
    #[serde(default)]
    pub sync_pairs: Vec<SyncPair>,
}

/// One local↔remote sync pair in the journal.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SyncPair {
    pub local: PathBuf,
    /// Remote folder object id — files land directly inside it.
    pub remote: String,
}

impl Journal {
    /// Unfinished uploads for a channel, including user-paused rows.
    pub fn unfinished_uploads(&self, channel_id: i64) -> Vec<&UploadJob> {
        self.uploads
            .iter()
            .filter(|j| j.channel_id == channel_id && j.manifest_msg_id.is_none())
            .collect()
    }

    /// Uploads that should resume automatically on the next open: this
    /// channel's unpaused jobs that never committed their visibility op.
    pub fn resumable_uploads(&self, channel_id: i64) -> Vec<&UploadJob> {
        self.unfinished_uploads(channel_id)
            .into_iter()
            .filter(|j| !j.paused)
            .collect()
    }

    pub fn load(path: &std::path::Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &std::path::Path) -> Result<()> {
        crate::config::atomic_json_write(path, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(size: i64) -> TelegramUploadSession {
        TelegramUploadSession::new(-42, size, size > 10 * 1024 * 1024, "md5".into())
    }

    #[test]
    fn chunk_receipts_round_trip_and_reject_conflicts() {
        let mut s = session(TELEGRAM_CHUNK_BYTES + 10);
        let bytes = vec![7u8; TELEGRAM_CHUNK_BYTES as usize];
        let r = s.receipt_for(0, &bytes).unwrap();
        assert!(s.record(r.clone()));
        assert!(s.record(r.clone()), "identical duplicate is idempotent");
        let mut bad = r;
        bad.sha256 = "00".into();
        assert!(!s.record(bad));
        assert_eq!(s.accepted_bytes(), TELEGRAM_CHUNK_BYTES);
        assert!(!s.is_complete());
    }

    #[test]
    fn verify_accepted_drops_chunks_that_no_longer_match() {
        let dir = std::env::temp_dir().join(format!("journal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("body.bin");
        let mut data = vec![0u8; (TELEGRAM_CHUNK_BYTES + 100) as usize];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        std::fs::write(&path, &data).unwrap();
        let mut s = session(data.len() as i64);
        for pix in 0..s.total_parts {
            let off = s.expected_offset(pix) as usize;
            let len = s.expected_len(pix) as usize;
            let r = s.receipt_for(pix, &data[off..off + len]).unwrap();
            assert!(s.record(r));
        }
        let mut changed = data.clone();
        changed[0] ^= 0xff;
        std::fs::write(&path, &changed).unwrap();
        let v = s.verify_accepted(&path, 0).unwrap();
        assert_eq!(v.verified, 1);
        assert_eq!(v.dropped, 1);
        assert_eq!(s.accepted.len(), 1);
        assert_eq!(s.accepted[0].index, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_survives_json_round_trip() {
        let mut s = session(1024);
        let r = s.receipt_for(0, &[3u8; 1024]).unwrap();
        s.record(r);
        let text = serde_json::to_string(&s).unwrap();
        let back: TelegramUploadSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back.file_id, -42);
        assert_eq!(back.accepted.len(), 1);
        assert_eq!(back.accepted[0].len, 1024);
    }

    #[test]
    fn upload_job_round_trip_preserves_encryption_pause_and_batch_state() {
        let mut single = session(1024);
        let receipt = single.receipt_for(0, &[9u8; 1024]).unwrap();
        single.record(receipt);
        let job = UploadJob {
            upload_uuid: "upload-key".into(),
            channel_id: 7,
            local_path: PathBuf::from("cipher.bin"),
            source_path: PathBuf::from("plain.bin"),
            name: "plain.bin".into(),
            parent: "folder".into(),
            stored_size: 2048,
            plaintext_size: 1024,
            source_size: 1024,
            source_mtime_secs: 12,
            source_mtime_nanos: 34,
            encrypted: true,
            enc_salt_b64: "salt".into(),
            enc_header_b64: "header".into(),
            paused: true,
            batch_id: "batch".into(),
            transient_source: false,
            parts: Vec::new(),
            single_session: Some(single),
            manifest_msg_id: None,
            started_at: 99,
        };
        let text = serde_json::to_string(&job).unwrap();
        let back: UploadJob = serde_json::from_str(&text).unwrap();
        assert_eq!(back.enc_salt_b64, "salt");
        assert_eq!(back.enc_header_b64, "header");
        assert!(back.paused);
        assert_eq!(back.batch_id, "batch");
        assert_eq!(back.single_session.unwrap().accepted_bytes(), 1024);
    }

    #[test]
    fn upload_job_identity_checks_size_and_mtime() {
        let dir = std::env::temp_dir().join(format!("journal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.bin");
        std::fs::write(&path, b"abcdef").unwrap();
        let (size, secs, nanos) = source_identity(&path);
        let job = UploadJob {
            upload_uuid: "u".into(),
            channel_id: 1,
            local_path: path.clone(),
            source_path: path.clone(),
            name: "source.bin".into(),
            parent: String::new(),
            stored_size: size,
            plaintext_size: size,
            source_size: size,
            source_mtime_secs: secs,
            source_mtime_nanos: nanos,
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
        assert!(job.source_identity_matches());
        std::fs::write(&path, b"abcdef!").unwrap();
        assert!(!job.source_identity_matches());
        std::fs::remove_dir_all(&dir).ok();
    }
}
