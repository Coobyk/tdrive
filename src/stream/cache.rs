//! Byte-range caching and fetch planning for the streaming server.
//!
//! Telegram is fetched in 1 MiB plaintext blocks. Blocks live in one
//! process-wide byte-bounded LRU; contiguous missing blocks are coalesced
//! into a single upstream range read, with a small sequential readahead.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

pub const TRANSPORT_BLOCK: u64 = 1024 * 1024;
pub const DEFAULT_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub const READAHEAD_BLOCKS: u64 = 1;
/// A request this close to the previous end is still sequential playback.
const SEQUENTIAL_SLACK: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub session: String,
    pub block: u64,
}

struct Entry {
    bytes: Arc<Vec<u8>>,
}

/// Byte-bounded LRU. At 1 MiB transport blocks the order deque is tiny,
/// so the linear touch is preferable to a linked-map dependency.
pub struct ByteLru {
    capacity: usize,
    used: usize,
    entries: HashMap<CacheKey, Entry>,
    order: VecDeque<CacheKey>,
}

impl ByteLru {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            used: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&mut self, key: &CacheKey) -> Option<Arc<Vec<u8>>> {
        let bytes = self.entries.get(key)?.bytes.clone();
        self.touch(key);
        Some(bytes)
    }

    /// Presence lookup that does not alter recency — scan planning must not
    /// mark every cached block as used when only a small range is read.
    pub fn peek(&self, key: &CacheKey) -> Option<Arc<Vec<u8>>> {
        self.entries.get(key).map(|e| e.bytes.clone())
    }

    pub fn insert(&mut self, key: CacheKey, bytes: Vec<u8>) {
        let len = bytes.len();
        if len > self.capacity {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.used = self.used.saturating_sub(old.bytes.len());
        }
        while self.used + len > self.capacity {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(ent) = self.entries.remove(&old) {
                self.used = self.used.saturating_sub(ent.bytes.len());
            }
        }
        self.used += len;
        self.entries.insert(
            key.clone(),
            Entry {
                bytes: Arc::new(bytes),
            },
        );
        self.order.push_back(key);
    }

    fn touch(&mut self, key: &CacheKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            if let Some(k) = self.order.remove(pos) {
                self.order.push_back(k);
            }
        }
    }

    pub fn capacity_bytes(&self) -> usize {
        self.capacity
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn used_bytes(&self) -> usize {
        self.used
    }

    #[cfg(test)]
    pub fn contains(&mut self, key: &CacheKey) -> bool {
        self.get(key).is_some()
    }
}

/// Per-session sequential-access state shared by every connection using
/// the same stream token.
#[derive(Default)]
pub struct AccessState {
    last_end: Mutex<Option<u64>>,
}

impl AccessState {
    pub fn is_sequential(&self, start: u64) -> bool {
        match *self.last_end.lock().unwrap() {
            Some(prev) => start >= prev && start - prev <= SEQUENTIAL_SLACK,
            None => false,
        }
    }

    pub fn finish(&self, end: u64) {
        // Seeks backwards must reset the cursor — otherwise warming the MP4
        // tail would pin it at EOF and disable readahead for the whole
        // playback. Concurrent players on one token can race this heuristic,
        // which only costs or forgoes one speculative block.
        *self.last_end.lock().unwrap() = Some(end);
    }
}

pub fn block_count(total: u64) -> u64 {
    total.div_ceil(TRANSPORT_BLOCK)
}

pub fn block_span(block: u64, total: u64) -> (u64, u64) {
    let start = block * TRANSPORT_BLOCK;
    (start, (start + TRANSPORT_BLOCK).min(total))
}

/// Plan upstream plaintext spans for `[start, end)`. `present` is indexed
/// by transport block. Missing required blocks are coalesced when adjacent;
/// sequential reads extend the leading fetch by `readahead` uncached blocks.
pub fn plan_fetch_spans(
    start: u64,
    end: u64,
    total: u64,
    present: &[bool],
    sequential: bool,
    readahead: u64,
) -> Vec<(u64, u64)> {
    if start >= end || start >= total || total == 0 {
        return Vec::new();
    }
    let end = end.min(total);
    let first = start / TRANSPORT_BLOCK;
    let last = (end - 1) / TRANSPORT_BLOCK;
    let blocks = block_count(total);
    let mut wanted = Vec::new();
    for b in first..=last {
        if !present.get(b as usize).copied().unwrap_or(false) {
            wanted.push(b);
        }
    }
    if sequential {
        let stop = (last + 1 + readahead).min(blocks);
        for b in (last + 1)..stop {
            if !present.get(b as usize).copied().unwrap_or(false) {
                wanted.push(b);
            }
        }
    }
    wanted.sort_unstable();
    wanted.dedup();

    let mut spans: Vec<(u64, u64)> = Vec::new();
    for b in wanted {
        let (bs, be) = block_span(b, total);
        if let Some(last_span) = spans.last_mut() {
            if last_span.1 == bs {
                last_span.1 = be;
                continue;
            }
        }
        spans.push((bs, be));
    }
    spans
}

/// Split a fetched aligned span into its transport blocks. The final block
/// may be short; interior short blocks indicate a truncated upstream read.
pub fn split_span_blocks(span_start: u64, bytes: &[u8], total: u64) -> Vec<(u64, Vec<u8>)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    let mut block = span_start / TRANSPORT_BLOCK;
    while off < bytes.len() {
        let (bs, be) = block_span(block, total);
        let want = (be - bs) as usize;
        let take = want.min(bytes.len() - off);
        out.push((block, bytes[off..off + take].to_vec()));
        off += take;
        block += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(session: &str, block: u64) -> CacheKey {
        CacheKey {
            session: session.into(),
            block,
        }
    }

    #[test]
    fn lru_evicts_oldest_by_bytes() {
        let mut lru = ByteLru::new(3);
        lru.insert(key("s", 0), vec![0]);
        lru.insert(key("s", 1), vec![1]);
        lru.insert(key("s", 2), vec![2]);
        assert_eq!(lru.len(), 3);
        lru.insert(key("s", 3), vec![3]);
        assert_eq!(lru.len(), 3);
        assert!(!lru.contains(&key("s", 0)));
        assert!(lru.contains(&key("s", 1)));
        assert_eq!(lru.used_bytes(), 3);
    }

    #[test]
    fn lru_hit_refreshes_eviction_order() {
        let mut lru = ByteLru::new(3);
        lru.insert(key("s", 0), vec![0]);
        lru.insert(key("s", 1), vec![1]);
        lru.insert(key("s", 2), vec![2]);
        assert!(lru.get(&key("s", 0)).is_some());
        lru.insert(key("s", 3), vec![3]);
        assert!(lru.contains(&key("s", 0)));
        assert!(!lru.contains(&key("s", 1)));
    }

    #[test]
    fn replacing_oversized_or_same_key_keeps_accounting_correct() {
        let mut lru = ByteLru::new(4);
        lru.insert(key("s", 0), vec![1, 2]);
        lru.insert(key("s", 0), vec![1]);
        assert_eq!(lru.used_bytes(), 1);
        lru.insert(key("s", 1), vec![0; 5]);
        assert_eq!(lru.used_bytes(), 1);
        assert!(!lru.contains(&key("s", 1)));
    }

    #[test]
    fn coalesces_adjacent_missing_blocks() {
        let total = 6 * TRANSPORT_BLOCK;
        let present = vec![false; 6];
        let spans = plan_fetch_spans(10, 3 * TRANSPORT_BLOCK + 7, total, &present, false, 0);
        assert_eq!(spans, vec![(0, 4 * TRANSPORT_BLOCK)]);
    }

    #[test]
    fn gaps_do_not_coalesce() {
        let total = 6 * TRANSPORT_BLOCK;
        let mut present = vec![false; 6];
        present[1] = true;
        let spans = plan_fetch_spans(10, 3 * TRANSPORT_BLOCK - 1, total, &present, false, 0);
        assert_eq!(
            spans,
            vec![
                (0, TRANSPORT_BLOCK),
                (2 * TRANSPORT_BLOCK, 3 * TRANSPORT_BLOCK)
            ]
        );
    }

    #[test]
    fn sequential_readahead_extends_only_tail() {
        let total = 6 * TRANSPORT_BLOCK;
        let mut present = vec![false; 6];
        present[2] = true;
        let spans = plan_fetch_spans(
            TRANSPORT_BLOCK + 1,
            TRANSPORT_BLOCK + 100,
            total,
            &present,
            true,
            2,
        );
        assert_eq!(
            spans,
            vec![
                (TRANSPORT_BLOCK, 2 * TRANSPORT_BLOCK),
                (3 * TRANSPORT_BLOCK, 4 * TRANSPORT_BLOCK)
            ]
        );
    }

    #[test]
    fn readahead_clips_at_eof() {
        let total = 2 * TRANSPORT_BLOCK + 17;
        let present = vec![false; 3];
        let spans = plan_fetch_spans(1, 10, total, &present, true, 8);
        assert_eq!(spans, vec![(0, total)]);
    }

    #[test]
    fn split_span_uses_short_tail_block() {
        let total = TRANSPORT_BLOCK + 25;
        let bytes = vec![7u8; (TRANSPORT_BLOCK + 25) as usize];
        let parts = split_span_blocks(0, &bytes, total);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].1.len(), TRANSPORT_BLOCK as usize);
        assert_eq!(parts[1].0, 1);
        assert_eq!(parts[1].1.len(), 25);
    }

    #[test]
    fn backward_seek_resets_sequential_cursor() {
        let state = AccessState::default();
        state.finish(10 * TRANSPORT_BLOCK);
        assert!(!state.is_sequential(0));
        state.finish(TRANSPORT_BLOCK);
        assert!(state.is_sequential(TRANSPORT_BLOCK));
    }
}
