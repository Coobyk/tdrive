//! Streaming local-folder discovery for photo/video backup.
//!
//! The walker is recursive but bounded: symlinks are never followed, depth is
//! capped, pages carry at most 128 assets, and callers receive each page as it
//! is produced rather than materializing a large library in memory.

use crate::backup_ledger::{BackupAsset, DEFAULT_PAGE_SIZE, media_kind_for_name};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanSummary {
    pub assets: usize,
    pub pages: usize,
}

/// Walk `root` and emit bounded pages through `emit`. `excluded_roots` are
/// exact-or-descendant path matches (normally TDrive's own data/staging dirs).
#[cfg(test)]
pub fn scan_media_tree(
    root: &Path,
    excluded_roots: &[PathBuf],
    page_size: usize,
    emit: impl FnMut(Vec<BackupAsset>) -> Result<()>,
) -> Result<ScanSummary> {
    scan_media_tree_after(root, excluded_roots, page_size, "", emit)
}

/// Resume-aware variant. `resume_after` is the last committed relative asset
/// id; entries at or before it in deterministic scan order are not emitted.
/// The walker still uses bounded directory reads and bounded pages — the
/// cursor survives process death without serializing host directory handles.
pub fn scan_media_tree_after(
    root: &Path,
    excluded_roots: &[PathBuf],
    page_size: usize,
    resume_after: &str,
    mut emit: impl FnMut(Vec<BackupAsset>) -> Result<()>,
) -> Result<ScanSummary> {
    if page_size == 0 || page_size > DEFAULT_PAGE_SIZE {
        bail!("invalid backup scan page size");
    }
    if resume_after.len() > 1024 {
        bail!("backup scan cursor too long");
    }
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if is_excluded(&root, excluded_roots) {
        bail!("backup source root is excluded");
    }
    let mut state = ScanState {
        root: root.clone(),
        excluded: excluded_roots,
        page_size,
        page: Vec::new(),
        summary: ScanSummary::default(),
        resume_after,
        skipping: !resume_after.is_empty(),
    };
    scan_dir(&root, 0, &mut state, &mut emit)?;
    if !state.page.is_empty() {
        emit_page(&mut state, &mut emit)?;
    }
    Ok(state.summary)
}

struct ScanState<'a> {
    root: PathBuf,
    excluded: &'a [PathBuf],
    page_size: usize,
    page: Vec<BackupAsset>,
    summary: ScanSummary,
    resume_after: &'a str,
    skipping: bool,
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    state: &mut ScanState<'_>,
    emit: &mut impl FnMut(Vec<BackupAsset>) -> Result<()>,
) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("scan backup directory {}", dir.display()))?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if depth < DEFAULT_MAX_DEPTH && !is_excluded(&path, state.excluded) {
                scan_dir(&path, depth + 1, state, emit)?;
            }
            continue;
        }
        if !file_type.is_file() || depth + 1 > DEFAULT_MAX_DEPTH {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(kind) = media_kind_for_name(&name) else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let rel = pathdiff(&state.root, &path);
        if rel.is_empty() {
            continue;
        }
        if state.skipping {
            match compare_rel(&rel, state.resume_after) {
                std::cmp::Ordering::Less => continue,
                std::cmp::Ordering::Equal => {
                    state.skipping = false;
                    continue;
                }
                // The cursor file can disappear while the process is down.
                // Component-order comparison still places us after every entry
                // already committed before it, so discovery resumes rather than
                // scanning nothing forever.
                std::cmp::Ordering::Greater => state.skipping = false,
            }
        }
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        let size = metadata.len() as i64;
        let rel_dir = rel
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        state.page.push(BackupAsset {
            asset_id: rel,
            version: format!("{modified}:{size}"),
            path,
            name,
            media_type: kind.to_string(),
            resource_id: String::new(),
            modified_at: modified,
            captured_at: 0,
            rel_dir,
            size,
        });
        state.summary.assets += 1;
        if state.page.len() == state.page_size {
            emit_page(state, emit)?;
        }
    }
    Ok(())
}

fn emit_page(
    state: &mut ScanState<'_>,
    emit: &mut impl FnMut(Vec<BackupAsset>) -> Result<()>,
) -> Result<()> {
    let page = std::mem::take(&mut state.page);
    if page.is_empty() {
        return Ok(());
    }
    state.summary.pages += 1;
    emit(page)
}

fn pathdiff(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Compare relative ids in the same order produced by sorted depth-first
/// traversal. Plain string ordering is wrong for names containing bytes below
/// `/` (for example `a!` versus children of directory `a`).
fn compare_rel(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ac = a.split('/');
    let mut bc = b.split('/');
    loop {
        match (ac.next(), bc.next()) {
            (Some(x), Some(y)) if x == y => continue,
            (Some(x), Some(y)) => return x.cmp(y),
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

fn normalize(path: &Path) -> String {
    let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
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

fn is_excluded(path: &Path, excluded: &[PathBuf]) -> bool {
    let path = normalize(path);
    excluded.iter().any(|root| {
        let root = normalize(root);
        path == root || path.starts_with(&(root + "/"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_tree() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "tdrive-scan-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(root.join("nested/deeper")).unwrap();
        root
    }

    #[test]
    fn scan_recurses_media_and_preserves_relative_layout() {
        let root = temp_tree();
        std::fs::write(root.join("top.jpg"), b"one").unwrap();
        std::fs::write(root.join("nested/movie.mov"), b"two").unwrap();
        std::fs::write(root.join("nested/deeper/raw.CR2"), b"three").unwrap();
        std::fs::write(root.join("nested/notes.txt"), b"ignore").unwrap();
        let mut pages = Vec::new();
        let summary = scan_media_tree(&root, &[], 128, |page| {
            pages.push(page);
            Ok(())
        })
        .unwrap();
        assert_eq!(summary.assets, 3);
        let assets = &pages[0];
        assert!(
            assets
                .iter()
                .any(|a| a.asset_id == "top.jpg" && a.rel_dir.is_empty())
        );
        assert!(
            assets
                .iter()
                .any(|a| a.asset_id == "nested/movie.mov" && a.rel_dir == "nested")
        );
        assert!(
            assets
                .iter()
                .any(|a| a.asset_id == "nested/deeper/raw.CR2" && a.rel_dir == "nested/deeper")
        );
        let movie = assets.iter().find(|a| a.name == "movie.mov").unwrap();
        assert_eq!(movie.media_type, "video");
        assert!(movie.version.ends_with(&format!(":{}", movie.size)));
    }

    #[test]
    fn scan_pages_are_bounded() {
        let root = temp_tree();
        for i in 0..5 {
            std::fs::write(root.join(format!("{i}.jpg")), b"x").unwrap();
        }
        let mut lens = Vec::new();
        let summary = scan_media_tree(&root, &[], 2, |page| {
            lens.push(page.len());
            Ok(())
        })
        .unwrap();
        assert_eq!(summary.pages, 3);
        assert_eq!(lens, vec![2, 2, 1]);
    }

    #[cfg(unix)]
    #[test]
    fn scan_skips_symlinks() {
        let root = temp_tree();
        std::fs::write(root.join("real.jpg"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("real.jpg"), root.join("link.jpg")).unwrap();
        let mut count = 0;
        scan_media_tree(&root, &[], 128, |page| {
            count += page.len();
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn scan_resumes_after_committed_cursor() {
        let root = temp_tree();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let mut assets = Vec::new();
        scan_media_tree_after(&root, &[], 2, "a.jpg", |page| {
            assets.extend(page.into_iter().map(|a| a.asset_id));
            Ok(())
        })
        .unwrap();
        assert_eq!(assets, vec!["b.jpg", "c.jpg"]);
    }

    #[test]
    fn scan_honors_excluded_roots() {
        let root = temp_tree();
        let excluded = root.join("nested");
        std::fs::write(root.join("nested/skip.jpg"), b"x").unwrap();
        std::fs::write(root.join("keep.jpg"), b"x").unwrap();
        let mut count = 0;
        scan_media_tree(&root, &[excluded], 128, |page| {
            count += page.len();
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
    }
}
