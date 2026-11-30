//! Per-device playback-position memory.
//!
//! Positions are local-only state (drive id + object id → resume position)
//! persisted as JSON and bounded by an LRU so long-lived installs do not
//! accumulate unbounded playback history.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

pub const PLAYBACK_POSITION_CAP: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaybackPosition {
    pub drive_id: i64,
    pub object_id: String,
    pub position_seconds: f64,
    pub duration_seconds: f64,
    pub updated_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PlaybackFile {
    #[serde(default)]
    entries: Vec<PlaybackPosition>,
}

pub struct PlaybackStore {
    path: PathBuf,
    capacity: usize,
    entries: HashMap<String, PlaybackPosition>,
    /// Oldest → newest keys.
    order: VecDeque<String>,
}

fn key(drive_id: i64, object_id: &str) -> String {
    format!("{drive_id}:{object_id}")
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

impl PlaybackStore {
    pub fn load(path: PathBuf, capacity: usize) -> Self {
        let mut store = Self {
            path,
            capacity,
            entries: HashMap::new(),
            order: VecDeque::new(),
        };
        let Ok(raw) = std::fs::read_to_string(&store.path) else {
            return store;
        };
        let Ok(file) = serde_json::from_str::<PlaybackFile>(&raw) else {
            return store;
        };
        for pos in file.entries {
            store.insert_existing(pos);
        }
        store.evict();
        store
    }

    fn insert_existing(&mut self, pos: PlaybackPosition) {
        let k = key(pos.drive_id, &pos.object_id);
        if self.entries.insert(k.clone(), pos).is_none() {
            self.order.push_back(k);
        }
    }

    pub fn get(&mut self, drive_id: i64, object_id: &str) -> Option<PlaybackPosition> {
        let k = key(drive_id, object_id);
        let pos = self.entries.get(&k)?.clone();
        self.touch(&k);
        Some(pos)
    }

    pub fn set(
        &mut self,
        drive_id: i64,
        object_id: String,
        position_seconds: f64,
        duration_seconds: f64,
    ) -> Result<PlaybackPosition> {
        let pos = PlaybackPosition {
            drive_id,
            object_id: object_id.clone(),
            position_seconds: position_seconds.max(0.0),
            duration_seconds: duration_seconds.max(0.0),
            updated_at: now_unix(),
        };
        let k = key(drive_id, &object_id);
        if self.entries.insert(k.clone(), pos.clone()).is_none() {
            self.order.push_back(k.clone());
        } else {
            self.touch(&k);
        }
        self.evict();
        self.save()?;
        Ok(pos)
    }

    fn touch(&mut self, k: &str) {
        if let Some(i) = self.order.iter().position(|x| x == k) {
            if let Some(k) = self.order.remove(i) {
                self.order.push_back(k);
            }
        }
    }

    fn evict(&mut self) {
        while self.entries.len() > self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let entries = self
            .order
            .iter()
            .filter_map(|k| self.entries.get(k).cloned())
            .collect();
        crate::config::atomic_json_write(&self.path, &PlaybackFile { entries })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn contains(&self, drive_id: i64, object_id: &str) -> bool {
        self.entries.contains_key(&key(drive_id, object_id))
    }
}

pub fn default_path() -> Result<PathBuf> {
    crate::config::playback_positions_path()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "tdrive-playback-test-{label}-{}.json",
            uuid::Uuid::new_v4()
        ))
    }

    #[test]
    fn set_get_and_persist_roundtrip() {
        let path = temp_path("roundtrip");
        let mut store = PlaybackStore::load(path.clone(), 4);
        let pos = store.set(7, "f:1".into(), 42.5, 100.0).unwrap();
        assert_eq!(pos.position_seconds, 42.5);
        drop(store);

        let mut loaded = PlaybackStore::load(path.clone(), 4);
        let got = loaded.get(7, "f:1").unwrap();
        assert_eq!(got.object_id, "f:1");
        assert_eq!(got.duration_seconds, 100.0);
        assert!(got.updated_at > 0);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn lru_evicts_oldest_and_refreshes_on_read() {
        let path = temp_path("lru");
        let mut store = PlaybackStore::load(path.clone(), 2);
        store.set(1, "a".into(), 1.0, 10.0).unwrap();
        store.set(1, "b".into(), 2.0, 10.0).unwrap();
        assert!(store.get(1, "a").is_some());
        store.set(1, "c".into(), 3.0, 10.0).unwrap();
        assert!(store.contains(1, "a"));
        assert!(!store.contains(1, "b"));
        assert!(store.contains(1, "c"));
        assert_eq!(store.len(), 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn updating_existing_key_does_not_duplicate_order() {
        let path = temp_path("update");
        let mut store = PlaybackStore::load(path.clone(), 2);
        store.set(1, "a".into(), 1.0, 10.0).unwrap();
        store.set(1, "a".into(), 8.0, 10.0).unwrap();
        store.set(1, "b".into(), 2.0, 10.0).unwrap();
        store.set(1, "c".into(), 3.0, 10.0).unwrap();
        assert!(!store.contains(1, "a"));
        assert_eq!(store.len(), 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn corrupt_file_starts_empty() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "not json").unwrap();
        let store = PlaybackStore::load(path.clone(), 2);
        assert_eq!(store.len(), 0);
        let _ = std::fs::remove_file(path);
    }
}
