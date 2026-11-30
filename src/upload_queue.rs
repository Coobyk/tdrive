//! Process-local upload batch queue state machine.
//!
//! The worker owns the only instance; this module intentionally has no
//! Telegram or filesystem I/O so ordering, pause, cancel, removal and retry
//! semantics are directly testable.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub const MAX_WAITING_BATCHES: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UploadBatchState {
    Waiting,
    Active,
    Paused,
    Done,
    Failed,
    Cancelled,
    Removed,
}

impl UploadBatchState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed | Self::Cancelled | Self::Removed
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Removed => "removed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UploadFileState {
    Pending,
    Active,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl UploadFileState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct UploadBatchFile {
    pub key: String,
    pub path: PathBuf,
    pub parent: String,
    pub name: String,
    pub state: UploadFileState,
    pub bytes_total: i64,
    pub bytes_sent: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UploadBatch {
    pub id: String,
    pub channel_id: i64,
    pub items: Vec<PathBuf>,
    pub parent: String,
    pub wrap: Option<String>,
    pub state: UploadBatchState,
    pub scan_done: bool,
    pub scan_error: Option<String>,
    pub files: Vec<UploadBatchFile>,
}

impl UploadBatch {
    pub fn new(
        id: String,
        channel_id: i64,
        items: Vec<PathBuf>,
        parent: String,
        wrap: Option<String>,
    ) -> Self {
        Self {
            id,
            channel_id,
            items,
            parent,
            wrap,
            state: UploadBatchState::Waiting,
            scan_done: false,
            scan_error: None,
            files: Vec::new(),
        }
    }

    pub fn file_mut(&mut self, key: &str) -> Option<&mut UploadBatchFile> {
        self.files.iter_mut().find(|f| f.key == key)
    }

    pub fn file(&self, key: &str) -> Option<&UploadBatchFile> {
        self.files.iter().find(|f| f.key == key)
    }

    pub fn all_files_terminal(&self) -> bool {
        !self.files.is_empty() && self.files.iter().all(|f| f.state.is_terminal())
    }

    pub fn has_failed_work(&self) -> bool {
        self.scan_error.is_some()
            || self
                .files
                .iter()
                .any(|f| f.state == UploadFileState::Failed)
    }

    pub fn aggregate(&self) -> BatchAggregate {
        let mut out = BatchAggregate {
            total_files: self.files.len(),
            ..Default::default()
        };
        for f in &self.files {
            out.total_bytes += f.bytes_total;
            out.sent_bytes += f.bytes_sent.min(f.bytes_total.max(0));
            match f.state {
                UploadFileState::Done => out.completed_files += 1,
                UploadFileState::Failed => out.failed_files += 1,
                UploadFileState::Cancelled => out.cancelled_files += 1,
                _ => {}
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchAggregate {
    pub total_files: usize,
    pub completed_files: usize,
    pub failed_files: usize,
    pub cancelled_files: usize,
    pub total_bytes: i64,
    pub sent_bytes: i64,
}

#[derive(Debug, Default)]
pub struct UploadQueue {
    batches: HashMap<String, UploadBatch>,
    order: Vec<String>,
}

impl UploadQueue {
    pub fn enqueue(&mut self, batch: UploadBatch) -> Result<()> {
        let waiting = self
            .batches
            .values()
            .filter(|b| b.channel_id == batch.channel_id && b.state == UploadBatchState::Waiting)
            .count();
        if waiting >= MAX_WAITING_BATCHES {
            bail!("upload queue is full (10 batches waiting)");
        }
        if self.batches.contains_key(&batch.id) {
            bail!("duplicate upload batch id");
        }
        self.order.push(batch.id.clone());
        self.batches.insert(batch.id.clone(), batch);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&UploadBatch> {
        self.batches.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut UploadBatch> {
        self.batches.get_mut(id)
    }

    pub fn batches(&self) -> impl Iterator<Item = &UploadBatch> {
        self.order.iter().filter_map(|id| self.batches.get(id))
    }

    /// The active slot is occupied by Active and Paused batches alike —
    /// pause must not let a later batch jump the per-drive FIFO order.
    pub fn has_open_batch(&self, channel_id: i64) -> bool {
        self.batches.values().any(|b| {
            b.channel_id == channel_id
                && matches!(b.state, UploadBatchState::Active | UploadBatchState::Paused)
        })
    }

    pub fn next_waiting(&self, channel_id: i64) -> Option<String> {
        self.order
            .iter()
            .filter_map(|id| self.batches.get(id))
            .filter(|b| b.channel_id == channel_id && b.state == UploadBatchState::Waiting)
            .map(|b| b.id.clone())
            .next()
    }

    pub fn activate(&mut self, id: &str) -> Result<()> {
        let Some(batch) = self.batches.get_mut(id) else {
            bail!("upload batch not found");
        };
        if batch.state != UploadBatchState::Waiting {
            bail!("upload batch is not waiting");
        }
        batch.state = UploadBatchState::Active;
        Ok(())
    }

    pub fn pause(&mut self, id: &str) -> Result<()> {
        let Some(batch) = self.batches.get_mut(id) else {
            bail!("upload batch not found");
        };
        if batch.state != UploadBatchState::Active {
            bail!("only an active upload batch can pause");
        }
        batch.state = UploadBatchState::Paused;
        Ok(())
    }

    pub fn resume(&mut self, id: &str) -> Result<()> {
        let Some(batch) = self.batches.get_mut(id) else {
            bail!("upload batch not found");
        };
        if batch.state != UploadBatchState::Paused {
            bail!("only a paused upload batch can resume");
        }
        batch.state = UploadBatchState::Active;
        Ok(())
    }

    /// Cancel the batch. Pending/paused files become cancelled immediately;
    /// Active files stay Active here because the worker separately cancels
    /// their transfer tokens and their terminal callbacks close them out.
    pub fn cancel(&mut self, id: &str) -> Result<()> {
        let Some(batch) = self.batches.get_mut(id) else {
            bail!("upload batch not found");
        };
        if batch.state.is_terminal() {
            bail!("upload batch is already finished");
        }
        batch.state = UploadBatchState::Cancelled;
        for file in &mut batch.files {
            if matches!(
                file.state,
                UploadFileState::Pending | UploadFileState::Paused
            ) {
                file.state = UploadFileState::Cancelled;
            }
        }
        Ok(())
    }

    /// Remove a batch that never started. Active batches must be cancelled
    /// instead so in-flight ownership/cleanup semantics stay explicit.
    pub fn remove_waiting(&mut self, id: &str) -> Result<UploadBatch> {
        if self
            .batches
            .get(id)
            .is_none_or(|b| b.state != UploadBatchState::Waiting)
        {
            bail!("only a waiting upload batch can be removed");
        }
        self.order.retain(|x| x != id);
        let mut batch = self.batches.remove(id).expect("checked above");
        batch.state = UploadBatchState::Removed;
        Ok(batch)
    }

    pub fn add_file(&mut self, batch_id: &str, file: UploadBatchFile) -> Result<()> {
        let Some(batch) = self.batches.get_mut(batch_id) else {
            bail!("upload batch not found");
        };
        if batch.file(&file.key).is_some() {
            bail!("duplicate upload file key");
        }
        batch.files.push(file);
        Ok(())
    }

    pub fn mark_file(
        &mut self,
        key: &str,
        state: UploadFileState,
        error: Option<String>,
    ) -> Result<Option<String>> {
        for batch in self.batches.values_mut() {
            if let Some(file) = batch.file_mut(key) {
                file.state = state;
                file.error = error;
                if state == UploadFileState::Done {
                    file.bytes_sent = file.bytes_total;
                }
                return Ok(Some(batch.id.clone()));
            }
        }
        Ok(None)
    }

    pub fn file_progress(&mut self, key: &str, sent: i64, total: i64) -> Option<String> {
        for batch in self.batches.values_mut() {
            if let Some(file) = batch.file_mut(key) {
                file.bytes_total = total.max(file.bytes_total);
                file.bytes_sent = sent.clamp(0, file.bytes_total.max(sent));
                return Some(batch.id.clone());
            }
        }
        None
    }

    pub fn scan_done(&mut self, batch_id: &str, error: Option<String>) -> Result<()> {
        let Some(batch) = self.batches.get_mut(batch_id) else {
            bail!("upload batch not found");
        };
        batch.scan_done = true;
        batch.scan_error = error;
        Ok(())
    }

    /// Move a finished batch to Done/Failed once scanning is complete and
    /// every discovered file reached a terminal state. Returns the new state.
    pub fn finalize_if_ready(&mut self, batch_id: &str) -> Option<UploadBatchState> {
        let batch = self.batches.get_mut(batch_id)?;
        if batch.state.is_terminal() || !batch.scan_done {
            return None;
        }
        if !batch.files.is_empty() && !batch.all_files_terminal() {
            return None;
        }
        batch.state = if batch.has_failed_work() {
            UploadBatchState::Failed
        } else {
            UploadBatchState::Done
        };
        Some(batch.state)
    }

    /// Retry current-session failed files. Successful and cancelled files
    /// are untouched; failed files keep their keys so journaled byte-level
    /// sessions resume instead of starting over.
    pub fn retry_failed(&mut self, batch_id: &str) -> Result<usize> {
        let Some(batch) = self.batches.get_mut(batch_id) else {
            bail!("upload batch not found");
        };
        if batch.state != UploadBatchState::Failed {
            bail!("only a failed upload batch can be retried");
        }
        let mut n = 0;
        for file in &mut batch.files {
            if file.state == UploadFileState::Failed {
                file.state = UploadFileState::Pending;
                file.error = None;
                file.bytes_sent = 0;
                n += 1;
            }
        }
        if n == 0 {
            bail!("upload batch has no failed files");
        }
        batch.scan_error = None;
        batch.state = UploadBatchState::Waiting;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(id: &str, channel: i64) -> UploadBatch {
        UploadBatch::new(id.into(), channel, Vec::new(), String::new(), None)
    }

    fn file(key: &str) -> UploadBatchFile {
        UploadBatchFile {
            key: key.into(),
            path: PathBuf::from(format!("/tmp/{key}")),
            parent: String::new(),
            name: key.into(),
            state: UploadFileState::Pending,
            bytes_total: 100,
            bytes_sent: 0,
            error: None,
        }
    }

    #[test]
    fn fifo_order_is_per_drive_and_waiting_cap_is_enforced() {
        let mut q = UploadQueue::default();
        q.enqueue(batch("a1", 1)).unwrap();
        q.enqueue(batch("a2", 1)).unwrap();
        q.enqueue(batch("b1", 2)).unwrap();
        q.activate("a1").unwrap();
        assert_eq!(q.next_waiting(1).as_deref(), Some("a2"));
        assert_eq!(q.next_waiting(2).as_deref(), Some("b1"));
        assert!(q.has_open_batch(1));
        assert!(!q.has_open_batch(2));

        let mut q = UploadQueue::default();
        q.enqueue(batch("active", 1)).unwrap();
        q.activate("active").unwrap();
        for i in 0..MAX_WAITING_BATCHES {
            q.enqueue(batch(&format!("w{i}"), 1)).unwrap();
        }
        assert!(q.enqueue(batch("overflow", 1)).is_err());
        q.enqueue(batch("other-drive", 2)).unwrap();
    }

    #[test]
    fn pause_keeps_fifo_slot_and_resume_reopens_it() {
        let mut q = UploadQueue::default();
        q.enqueue(batch("a", 1)).unwrap();
        q.enqueue(batch("b", 1)).unwrap();
        q.activate("a").unwrap();
        q.pause("a").unwrap();
        assert!(q.has_open_batch(1));
        assert!(q.resume("a").is_ok());
        assert_eq!(q.get("a").unwrap().state, UploadBatchState::Active);
    }

    #[test]
    fn cancel_marks_only_unstarted_files_cancelled() {
        let mut q = UploadQueue::default();
        q.enqueue(batch("a", 1)).unwrap();
        q.activate("a").unwrap();
        q.add_file("a", file("pending")).unwrap();
        q.add_file("a", file("active")).unwrap();
        q.mark_file("active", UploadFileState::Active, None)
            .unwrap();
        q.cancel("a").unwrap();
        let b = q.get("a").unwrap();
        assert_eq!(b.file("pending").unwrap().state, UploadFileState::Cancelled);
        assert_eq!(b.file("active").unwrap().state, UploadFileState::Active);
    }

    #[test]
    fn remove_only_applies_to_waiting_batches() {
        let mut q = UploadQueue::default();
        q.enqueue(batch("a", 1)).unwrap();
        q.enqueue(batch("b", 1)).unwrap();
        q.activate("a").unwrap();
        assert!(q.remove_waiting("a").is_err());
        let removed = q.remove_waiting("b").unwrap();
        assert_eq!(removed.state, UploadBatchState::Removed);
        assert!(q.get("b").is_none());
    }

    #[test]
    fn finalize_failed_then_retry_only_failed_files() {
        let mut q = UploadQueue::default();
        q.enqueue(batch("a", 1)).unwrap();
        q.activate("a").unwrap();
        q.add_file("a", file("good")).unwrap();
        q.add_file("a", file("bad")).unwrap();
        q.scan_done("a", None).unwrap();
        q.mark_file("good", UploadFileState::Done, None).unwrap();
        q.mark_file("bad", UploadFileState::Failed, Some("io".into()))
            .unwrap();
        assert_eq!(q.finalize_if_ready("a"), Some(UploadBatchState::Failed));
        assert_eq!(q.retry_failed("a").unwrap(), 1);
        let b = q.get("a").unwrap();
        assert_eq!(b.state, UploadBatchState::Waiting);
        assert_eq!(b.file("good").unwrap().state, UploadFileState::Done);
        assert_eq!(b.file("bad").unwrap().state, UploadFileState::Pending);
    }

    #[test]
    fn scan_completion_finalizes_empty_and_scan_failed_batches() {
        let mut q = UploadQueue::default();
        q.enqueue(batch("empty", 1)).unwrap();
        q.activate("empty").unwrap();
        q.scan_done("empty", None).unwrap();
        assert_eq!(q.finalize_if_ready("empty"), Some(UploadBatchState::Done));

        q.enqueue(batch("scan-error", 1)).unwrap();
        q.activate("scan-error").unwrap();
        q.scan_done("scan-error", Some("permission denied".into()))
            .unwrap();
        assert_eq!(
            q.finalize_if_ready("scan-error"),
            Some(UploadBatchState::Failed)
        );
    }

    #[test]
    fn aggregate_counts_files_and_bytes() {
        let mut b = batch("a", 1);
        b.files.push(file("a"));
        b.files.push(file("b"));
        b.files[0].state = UploadFileState::Done;
        b.files[0].bytes_sent = 100;
        b.files[1].state = UploadFileState::Failed;
        b.files[1].bytes_sent = 40;
        let a = b.aggregate();
        assert_eq!(a.total_files, 2);
        assert_eq!(a.completed_files, 1);
        assert_eq!(a.failed_files, 1);
        assert_eq!(a.total_bytes, 200);
        assert_eq!(a.sent_bytes, 140);
    }
}
