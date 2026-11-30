use crate::project::{EntryRef, Namespace};
use crate::wire;
use anyhow::{Context, Result, anyhow, bail};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tar::EntryType;

pub const IMPORT_FILE_MAX_BYTES: i64 = 40 * 1024 * 1024 * 1024;
pub const MAX_IMPORT_ITEMS: usize = 10_000;
pub const MAX_IMPORT_ERROR_DETAILS: usize = 20;
pub const ARCHIVE_EXTRACTED_FILE_LIMIT: usize = 10_000;
pub const ARCHIVE_EXTRACTED_BYTES_LIMIT_FLOOR: i64 = 512 * 1024 * 1024;
pub const ARCHIVE_EXTRACTED_BYTES_LIMIT_MULTIPLIER: i64 = 8;
pub const MAX_IMPORT_ARCHIVE_SCAN_ENTRIES: usize = MAX_IMPORT_ITEMS * 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub rel_path: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct ArchiveScan {
    pub format: ArchiveFormat,
    pub entries: Vec<ArchiveEntry>,
    pub unsafe_entries: Vec<String>,
    pub skipped_special: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderCollisionPolicy {
    Numbered,
    Merge,
}

impl Default for FolderCollisionPolicy {
    fn default() -> Self {
        Self::Numbered
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCollisionPolicy {
    Skip,
    KeepBoth,
}

impl Default for FileCollisionPolicy {
    fn default() -> Self {
        Self::KeepBoth
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveImportMode {
    UploadAsIs,
    Extract,
}

impl Default for ArchiveImportMode {
    fn default() -> Self {
        Self::Extract
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCollision {
    pub path: String,
    pub incoming_kind: String,
    pub existing_kind: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCollisionAnalysis {
    pub folder_collisions: usize,
    pub file_collisions: usize,
    pub samples: Vec<ImportCollision>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportPlan {
    pub files: usize,
    pub folders: usize,
    pub bytes: i64,
    pub oversize: usize,
    pub empty: usize,
    pub archives: usize,
    pub ignored: usize,
    pub max_bytes: i64,
    pub max_items: usize,
    pub limit_exceeded: bool,
    pub error_count: usize,
    pub errors: Vec<String>,
    pub collisions: ImportCollisionAnalysis,
}

impl Default for ImportPlan {
    fn default() -> Self {
        Self {
            files: 0,
            folders: 0,
            bytes: 0,
            oversize: 0,
            empty: 0,
            archives: 0,
            ignored: 0,
            max_bytes: IMPORT_FILE_MAX_BYTES,
            max_items: MAX_IMPORT_ITEMS,
            limit_exceeded: false,
            error_count: 0,
            errors: Vec::new(),
            collisions: ImportCollisionAnalysis::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportPhase {
    Scanning,
    Extracting,
    CreatingFolders,
    Uploading,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportCompletionStatus {
    Done,
    Failed,
    Canceled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportProgressUpdate {
    pub id: String,
    pub phase: ImportPhase,
    pub total_files: usize,
    pub completed_files: usize,
    pub failed_files: usize,
    pub skipped_files: usize,
    pub total_bytes: i64,
    pub completed_bytes: i64,
    pub active_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportFailure {
    pub path: String,
    pub message: String,
    pub code: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportExecutionSummary {
    pub id: String,
    pub status: ImportCompletionStatus,
    pub files_uploaded: usize,
    pub files_failed: usize,
    pub files_skipped: usize,
    pub files_unattempted: usize,
    pub folders_created: usize,
    pub folders_merged: usize,
    pub conflicts_skipped: usize,
    pub oversize: usize,
    pub empty: usize,
    pub ignored: usize,
    pub bytes_uploaded: i64,
    pub total_bytes: i64,
    pub error_count: usize,
    pub errors: Vec<String>,
    pub failures: Vec<ImportFailure>,
}

impl ImportExecutionSummary {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status: ImportCompletionStatus::Done,
            files_uploaded: 0,
            files_failed: 0,
            files_skipped: 0,
            files_unattempted: 0,
            folders_created: 0,
            folders_merged: 0,
            conflicts_skipped: 0,
            oversize: 0,
            empty: 0,
            ignored: 0,
            bytes_uploaded: 0,
            total_bytes: 0,
            error_count: 0,
            errors: Vec::new(),
            failures: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportSinkError {
    pub message: String,
    pub code: String,
    pub retryable: bool,
}

impl ImportSinkError {
    pub fn new(message: impl Into<String>, code: impl Into<String>, retryable: bool) -> Self {
        Self {
            message: message.into(),
            code: code.into(),
            retryable,
        }
    }

    pub fn canceled() -> Self {
        Self::new("import cancelled", "canceled", false)
    }
}

impl std::fmt::Display for ImportSinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ImportSinkError {}

pub trait ImportSink {
    fn is_cancelled(&self) -> bool {
        false
    }

    fn create_folder(
        &mut self,
        id: &str,
        parent: &str,
        name: &str,
    ) -> impl std::future::Future<Output = Result<(), ImportSinkError>> + Send;

    fn upload_file(
        &mut self,
        path: &Path,
        parent: &str,
        name: &str,
        label: &str,
    ) -> impl std::future::Future<Output = Result<(), ImportSinkError>> + Send;
}

#[derive(Debug, Clone)]
pub struct ScannedDir {
    pub rel_path: String,
}

#[derive(Debug, Clone)]
pub struct ScannedFile {
    pub rel_path: String,
    pub local_path: PathBuf,
    pub size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ImportTreeScan {
    pub dirs: Vec<ScannedDir>,
    pub files: Vec<ScannedFile>,
    pub empty: usize,
    pub oversize: usize,
    pub ignored: usize,
    pub scan_errors: Vec<String>,
    pub limit_exceeded: bool,
}

impl ImportTreeScan {
    pub fn total_bytes(&self) -> i64 {
        self.files.iter().map(|f| f.size as i64).sum()
    }
}

#[derive(Debug, Clone)]
pub struct ArchiveExtraction {
    pub dir: PathBuf,
    pub files: usize,
    pub bytes: i64,
    pub oversize: usize,
    pub empty: usize,
    pub ignored: usize,
    pub skipped_special: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileEligibility {
    Upload,
    Empty,
    Oversize,
}

fn file_eligibility(size: u64, encrypted: bool) -> FileEligibility {
    if size == 0 && !encrypted {
        FileEligibility::Empty
    } else if size > IMPORT_FILE_MAX_BYTES as u64 {
        FileEligibility::Oversize
    } else {
        FileEligibility::Upload
    }
}

pub fn archive_format_from_extension(path: &Path) -> Option<ArchiveFormat> {
    let lower = path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if lower.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if lower.ends_with(".tar") {
        Some(ArchiveFormat::Tar)
    } else {
        None
    }
}

fn tar_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 262 && &bytes[257..262] == b"ustar"
}

fn read_prefix(mut reader: impl Read, len: usize) -> io::Result<Vec<u8>> {
    let mut out = vec![0; len];
    let mut used = 0;
    while used < len {
        let n = reader.read(&mut out[used..])?;
        if n == 0 {
            break;
        }
        used += n;
    }
    out.truncate(used);
    Ok(out)
}

pub fn archive_format_from_magic(path: &Path) -> Result<Option<ArchiveFormat>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let head = read_prefix(file, 262)?;
    if head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"PK\x07\x08")
    {
        return Ok(Some(ArchiveFormat::Zip));
    }
    if tar_magic(&head) {
        return Ok(Some(ArchiveFormat::Tar));
    }
    if head.starts_with(b"\x1f\x8b") {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let inner = read_prefix(GzDecoder::new(file), 262).context("read gzip header")?;
        if tar_magic(&inner) {
            return Ok(Some(ArchiveFormat::TarGz));
        }
    }
    Ok(None)
}

pub fn detect_archive_format(path: &Path) -> Result<ArchiveFormat> {
    let by_ext = archive_format_from_extension(path);
    let by_magic = archive_format_from_magic(path)?;
    match (by_ext, by_magic) {
        (Some(a), Some(b)) if a == b => Ok(a),
        (Some(a), Some(b)) => bail!(
            "archive extension implies {:?} but magic bytes imply {:?}",
            a,
            b
        ),
        (Some(a), None) => Ok(a),
        (None, Some(b)) => Ok(b),
        (None, None) => bail!("unsupported archive type: {}", path.display()),
    }
}

pub fn sanitize_archive_path(name: &str) -> Result<String> {
    if name.contains('\0') {
        bail!("archive entry contains a NUL byte");
    }
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        bail!("absolute archive entry path");
    }
    if normalized.len() >= 2 {
        let bytes = normalized.as_bytes();
        if bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            bail!("absolute archive entry path");
        }
    }
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => bail!("archive entry escapes its root"),
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        bail!("empty archive entry path");
    }
    Ok(parts.join("/"))
}

fn is_ignored_import_name(name: &str, directory: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if matches!(
        lower.as_str(),
        ".ds_store" | "thumbs.db" | "desktop.ini" | ".localized"
    ) || lower.starts_with("._")
    {
        return true;
    }
    if directory
        && matches!(
            lower.as_str(),
            ".cache"
                | ".git"
                | ".hg"
                | ".mypy_cache"
                | ".nox"
                | ".pytest_cache"
                | ".ruff_cache"
                | ".svn"
                | ".tox"
                | ".venv"
                | "__macosx"
                | "__pycache__"
                | "node_modules"
        )
    {
        return true;
    }
    lower.ends_with(".pyc") || lower.ends_with(".pyo") || lower.ends_with(".tsbuildinfo")
}

fn ignored_archive_root(rel_path: &str, entry_is_dir: bool) -> Option<String> {
    let parts: Vec<&str> = rel_path.split('/').filter(|p| !p.is_empty()).collect();
    for (index, part) in parts.iter().enumerate() {
        let directory = index + 1 < parts.len() || entry_is_dir;
        if is_ignored_import_name(part, directory) {
            return Some(parts[..=index].join("/"));
        }
    }
    None
}

fn ignored_archive_roots(entries: &[ArchiveEntry]) -> usize {
    entries
        .iter()
        .filter_map(|e| ignored_archive_root(&e.rel_path, e.is_dir))
        .collect::<BTreeSet<_>>()
        .len()
}

pub fn archive_folder_name(path: &Path) -> String {
    let base = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "archive".into());
    let lower = base.to_ascii_lowercase();
    for ext in [".tar.gz", ".tgz", ".tar", ".zip"] {
        if lower.ends_with(ext) {
            return base[..base.len() - ext.len()].to_string();
        }
    }
    base
}

fn archive_duplicate_root(entries: &[ArchiveEntry], top_name: &str) -> String {
    let top_name = top_name.trim();
    if top_name.is_empty() {
        return String::new();
    }
    let mut seen_uploadable = false;
    let mut root = String::new();
    for entry in entries {
        if entry.is_dir || ignored_archive_root(&entry.rel_path, entry.is_dir).is_some() {
            continue;
        }
        let mut split = entry.rel_path.splitn(2, '/');
        let first = split.next().unwrap_or_default();
        let rest = split.next().unwrap_or_default();
        if rest.is_empty() || !first.eq_ignore_ascii_case(top_name) {
            return String::new();
        }
        if root.is_empty() {
            root = first.to_string();
        }
        seen_uploadable = true;
    }
    if seen_uploadable { root } else { String::new() }
}

fn strip_archive_root<'a>(rel: &'a str, root: &str) -> &'a str {
    if root.is_empty() {
        return rel;
    }
    if rel == root {
        return "";
    }
    rel.strip_prefix(&format!("{root}/")).unwrap_or(rel)
}

pub fn scan_archive(path: &Path) -> Result<ArchiveScan> {
    match detect_archive_format(path)? {
        ArchiveFormat::Zip => scan_zip(path),
        ArchiveFormat::Tar => scan_tar(path, false),
        ArchiveFormat::TarGz => scan_tar(path, true),
    }
}

fn scan_zip(path: &Path) -> Result<ArchiveScan> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).context("open zip archive")?;
    let mut out = ArchiveScan {
        format: ArchiveFormat::Zip,
        entries: Vec::new(),
        unsafe_entries: Vec::new(),
        skipped_special: 0,
    };
    if zip.len() > MAX_IMPORT_ARCHIVE_SCAN_ENTRIES {
        bail!("archive has too many entries to inspect safely");
    }
    for index in 0..zip.len() {
        let file = zip.by_index(index).context("read zip entry")?;
        let name = file.name().context("decode zip entry name")?.into_owned();
        let rel = match sanitize_archive_path(&name) {
            Ok(rel) => rel,
            Err(_) => {
                out.unsafe_entries.push(name);
                continue;
            }
        };
        if file.is_symlink() {
            out.skipped_special += 1;
            continue;
        }
        if file.is_dir() {
            out.entries.push(ArchiveEntry {
                rel_path: rel,
                size: 0,
                is_dir: true,
            });
        } else if file.is_file() {
            out.entries.push(ArchiveEntry {
                rel_path: rel,
                size: file.size(),
                is_dir: false,
            });
        } else {
            out.skipped_special += 1;
        }
    }
    Ok(out)
}

fn scan_tar(path: &Path, gzipped: bool) -> Result<ArchiveScan> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let reader: Box<dyn Read> = if gzipped {
        Box::new(GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut archive = tar::Archive::new(reader);
    let mut out = ArchiveScan {
        format: if gzipped {
            ArchiveFormat::TarGz
        } else {
            ArchiveFormat::Tar
        },
        entries: Vec::new(),
        unsafe_entries: Vec::new(),
        skipped_special: 0,
    };
    let entries = archive.entries().context("read tar archive")?;
    for (index, entry) in entries.enumerate() {
        if index >= MAX_IMPORT_ARCHIVE_SCAN_ENTRIES {
            bail!("archive has too many entries to inspect safely");
        }
        let entry = entry.context("read tar entry")?;
        let name = entry
            .path()
            .context("decode tar entry name")?
            .to_string_lossy()
            .into_owned();
        let rel = match sanitize_archive_path(&name) {
            Ok(rel) => rel,
            Err(_) => {
                out.unsafe_entries.push(name);
                continue;
            }
        };
        match entry.header().entry_type() {
            EntryType::Directory => out.entries.push(ArchiveEntry {
                rel_path: rel,
                size: 0,
                is_dir: true,
            }),
            EntryType::Regular | EntryType::Continuous => out.entries.push(ArchiveEntry {
                rel_path: rel,
                size: entry.header().size().unwrap_or(0),
                is_dir: false,
            }),
            _ => out.skipped_special += 1,
        }
    }
    Ok(out)
}

fn archive_extract_total_limit() -> i64 {
    let total = IMPORT_FILE_MAX_BYTES.saturating_mul(ARCHIVE_EXTRACTED_BYTES_LIMIT_MULTIPLIER);
    total.max(ARCHIVE_EXTRACTED_BYTES_LIMIT_FLOOR)
}

fn safe_join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|p| !p.is_empty())
        .fold(root.to_path_buf(), |p, part| p.join(part))
}

fn create_unique_extract_file(dest: &Path) -> Result<(File, PathBuf)> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    match OpenOptions::new().create_new(true).write(true).open(dest) {
        Ok(file) => return Ok((file, dest.to_path_buf())),
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new(""));
    let ext = dest
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    for n in 2..10_000 {
        let candidate = parent.join(format!("{stem} ({n}){ext}"));
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    bail!(
        "could not find a free extraction name for {}",
        dest.display()
    )
}

struct CancelReader<'a, R, F> {
    inner: R,
    cancel: &'a F,
}

impl<R: Read, F: Fn() -> bool> Read for CancelReader<'_, R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.cancel)() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "import cancelled",
            ));
        }
        self.inner.read(buf)
    }
}

fn write_extracted_entry<R: Read, F: Fn() -> bool>(
    reader: R,
    rel: &str,
    declared_size: u64,
    dir: &Path,
    encrypted: bool,
    stats: &mut ArchiveExtraction,
    cancel: &F,
) -> Result<()> {
    if ignored_archive_root(rel, false).is_some() || rel.is_empty() {
        return Ok(());
    }
    if declared_size == 0 && !encrypted {
        stats.empty += 1;
        return Ok(());
    }
    if declared_size > IMPORT_FILE_MAX_BYTES as u64 {
        stats.oversize += 1;
        return Ok(());
    }
    if stats.files >= ARCHIVE_EXTRACTED_FILE_LIMIT {
        bail!("archive contains more than {ARCHIVE_EXTRACTED_FILE_LIMIT} uploadable files");
    }
    let total_limit = archive_extract_total_limit();
    let remaining = total_limit - stats.bytes;
    if remaining <= 0 || declared_size as i64 > remaining {
        bail!("archive expands past {total_limit} bytes");
    }
    let dest = safe_join(dir, rel);
    if !dest.starts_with(dir) {
        bail!("unsafe archive entry path: {rel}");
    }
    let (file, actual_dest) = create_unique_extract_file(&dest)?;
    let read_cap = (IMPORT_FILE_MAX_BYTES as u64)
        .saturating_add(1)
        .min(remaining as u64 + 1);
    let limited = reader.take(read_cap);
    let mut cancel_reader = CancelReader {
        inner: limited,
        cancel,
    };
    let mut writer = io::BufWriter::new(file);
    let written = io::copy(&mut cancel_reader, &mut writer);
    let flush = writer.flush();
    let written = match (written, flush) {
        (Ok(n), Ok(())) => n,
        (Err(e), _) => {
            let _ = fs::remove_file(&actual_dest);
            return Err(e.into());
        }
        (Ok(_), Err(e)) => {
            let _ = fs::remove_file(&actual_dest);
            return Err(e.into());
        }
    };
    if written as i64 > remaining {
        let _ = fs::remove_file(&actual_dest);
        bail!("archive expands past {total_limit} bytes");
    }
    match file_eligibility(written, encrypted) {
        FileEligibility::Empty => {
            stats.empty += 1;
            let _ = fs::remove_file(&actual_dest);
        }
        FileEligibility::Oversize => {
            stats.oversize += 1;
            let _ = fs::remove_file(&actual_dest);
        }
        FileEligibility::Upload => {
            stats.files += 1;
            stats.bytes += written as i64;
        }
    }
    Ok(())
}

fn extract_zip_entries<F: Fn() -> bool>(
    path: &Path,
    scan: &ArchiveScan,
    strip_root: &str,
    dir: &Path,
    encrypted: bool,
    stats: &mut ArchiveExtraction,
    cancel: &F,
) -> Result<()> {
    let file = File::open(path)?;
    let mut zip = zip::ZipArchive::new(file).context("open zip archive")?;
    for index in 0..zip.len() {
        if cancel() {
            bail!("import cancelled");
        }
        let mut file = zip.by_index(index).context("open zip entry")?;
        if !file.is_file() || file.is_symlink() {
            continue;
        }
        let name = file.name().context("decode zip entry name")?.into_owned();
        let rel = match sanitize_archive_path(&name) {
            Ok(rel) => rel,
            Err(_) => continue,
        };
        let rel = strip_archive_root(&rel, strip_root).to_string();
        let size = file.size();
        write_extracted_entry(&mut file, &rel, size, dir, encrypted, stats, cancel)?;
    }
    let _ = scan;
    Ok(())
}

fn extract_tar_entries<F: Fn() -> bool>(
    path: &Path,
    gzipped: bool,
    strip_root: &str,
    dir: &Path,
    encrypted: bool,
    stats: &mut ArchiveExtraction,
    cancel: &F,
) -> Result<()> {
    let file = File::open(path)?;
    let reader: Box<dyn Read> = if gzipped {
        Box::new(GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().context("read tar archive")? {
        if cancel() {
            bail!("import cancelled");
        }
        let mut entry = entry.context("read tar entry")?;
        if !matches!(
            entry.header().entry_type(),
            EntryType::Regular | EntryType::Continuous
        ) {
            continue;
        }
        let name = entry
            .path()
            .context("decode tar entry name")?
            .to_string_lossy()
            .into_owned();
        let rel = match sanitize_archive_path(&name) {
            Ok(rel) => rel,
            Err(_) => continue,
        };
        let rel = strip_archive_root(&rel, strip_root).to_string();
        let size = entry.header().size().unwrap_or(0);
        write_extracted_entry(&mut entry, &rel, size, dir, encrypted, stats, cancel)?;
    }
    Ok(())
}

pub fn extract_archive_to_staging(
    archive_path: &Path,
    staging_parent: &Path,
    encrypted: bool,
) -> Result<ArchiveExtraction> {
    extract_archive_to_staging_with_cancel(archive_path, staging_parent, encrypted, || false)
}

pub fn extract_archive_to_staging_with_cancel<F>(
    archive_path: &Path,
    staging_parent: &Path,
    encrypted: bool,
    cancel: F,
) -> Result<ArchiveExtraction>
where
    F: Fn() -> bool,
{
    let scan = scan_archive(archive_path)?;
    fs::create_dir_all(staging_parent)?;
    let dir = staging_parent.join(format!("tdrive-import-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    let strip_root = archive_duplicate_root(&scan.entries, &archive_folder_name(archive_path));
    let mut stats = ArchiveExtraction {
        dir: dir.clone(),
        files: 0,
        bytes: 0,
        oversize: 0,
        empty: 0,
        ignored: ignored_archive_roots(&scan.entries),
        skipped_special: scan.skipped_special,
    };
    let result = match scan.format {
        ArchiveFormat::Zip => extract_zip_entries(
            archive_path,
            &scan,
            &strip_root,
            &dir,
            encrypted,
            &mut stats,
            &cancel,
        ),
        ArchiveFormat::Tar => extract_tar_entries(
            archive_path,
            false,
            &strip_root,
            &dir,
            encrypted,
            &mut stats,
            &cancel,
        ),
        ArchiveFormat::TarGz => extract_tar_entries(
            archive_path,
            true,
            &strip_root,
            &dir,
            encrypted,
            &mut stats,
            &cancel,
        ),
    };
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(stats)
}

fn rel_join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

pub fn scan_folder_tree(root: &Path, encrypted: bool) -> Result<ImportTreeScan> {
    if !root.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let mut out = ImportTreeScan::default();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel_dir)) = stack.pop() {
        if out.dirs.len() + out.files.len() >= MAX_IMPORT_ITEMS {
            out.limit_exceeded = true;
            break;
        }
        let read = match fs::read_dir(&dir) {
            Ok(read) => read,
            Err(e) => {
                out.scan_errors.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        let mut entries = Vec::new();
        for entry in read {
            match entry {
                Ok(entry) => entries.push(entry),
                Err(e) => out.scan_errors.push(format!("{}: {e}", dir.display())),
            }
        }
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if out.dirs.len() + out.files.len() >= MAX_IMPORT_ITEMS {
                out.limit_exceeded = true;
                break;
            }
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(e) => {
                    out.scan_errors
                        .push(format!("{}: {e}", entry.path().display()));
                    continue;
                }
            };
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = file_type.is_dir();
            if is_ignored_import_name(&name, is_dir) {
                out.ignored += 1;
                continue;
            }
            let rel = rel_join(&rel_dir, &name);
            if is_dir {
                out.dirs.push(ScannedDir {
                    rel_path: rel.clone(),
                });
                stack.push((entry.path(), rel));
            } else if file_type.is_file() {
                let size = match entry.metadata() {
                    Ok(m) => m.len(),
                    Err(e) => {
                        out.scan_errors
                            .push(format!("{}: {e}", entry.path().display()));
                        continue;
                    }
                };
                match file_eligibility(size, encrypted) {
                    FileEligibility::Empty => out.empty += 1,
                    FileEligibility::Oversize => out.oversize += 1,
                    FileEligibility::Upload => out.files.push(ScannedFile {
                        rel_path: rel,
                        local_path: entry.path(),
                        size,
                    }),
                }
            }
        }
    }
    out.dirs.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}

fn plan_add_error(plan: &mut ImportPlan, name: &str, err: impl std::fmt::Display) {
    plan.error_count += 1;
    if plan.errors.len() < MAX_IMPORT_ERROR_DETAILS {
        plan.errors.push(format!("{name}: {err}"));
    }
}

fn plan_check_item_limit(plan: &mut ImportPlan) -> bool {
    if plan.files + plan.folders > plan.max_items {
        plan.limit_exceeded = true;
        false
    } else {
        true
    }
}

fn plan_file(plan: &mut ImportPlan, size: u64, encrypted: bool) -> bool {
    match file_eligibility(size, encrypted) {
        FileEligibility::Empty => {
            plan.empty += 1;
            true
        }
        FileEligibility::Oversize => {
            plan.oversize += 1;
            true
        }
        FileEligibility::Upload => {
            plan.files += 1;
            plan.bytes += size as i64;
            plan_check_item_limit(plan)
        }
    }
}

#[derive(Debug, Clone)]
struct LogicalEntry {
    path: String,
    is_dir: bool,
}

fn logical_parent(path: &str) -> &str {
    path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn logical_name(path: &str) -> &str {
    path.rsplit_once('/').map(|(_, n)| n).unwrap_or(path)
}

fn analyze_collisions(
    entries: &[LogicalEntry],
    namespace: &Namespace,
    destination_parent: &str,
) -> ImportCollisionAnalysis {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|e| (e.path.matches('/').count(), e.path.clone()));
    let mut out = ImportCollisionAnalysis::default();
    let mut existing_dirs: HashMap<String, String> = HashMap::new();
    for entry in sorted {
        let parent_logical = logical_parent(&entry.path);
        let remote_parent = if parent_logical.is_empty() {
            destination_parent.to_string()
        } else {
            match existing_dirs.get(parent_logical) {
                Some(id) => id.clone(),
                None => continue,
            }
        };
        let name = logical_name(&entry.path);
        let Some(child) = namespace.find_child(&remote_parent, name) else {
            continue;
        };
        let existing_kind = match child {
            EntryRef::Folder(_) => "folder",
            EntryRef::File(_) => "file",
        };
        if entry.is_dir {
            out.folder_collisions += 1;
        } else {
            out.file_collisions += 1;
        }
        if out.samples.len() < MAX_IMPORT_ERROR_DETAILS {
            out.samples.push(ImportCollision {
                path: entry.path.clone(),
                incoming_kind: if entry.is_dir { "folder" } else { "file" }.to_string(),
                existing_kind: existing_kind.to_string(),
            });
        }
        if let (true, EntryRef::Folder(folder)) = (entry.is_dir, child) {
            existing_dirs.insert(entry.path.clone(), folder.id.clone());
        }
    }
    out
}

fn add_scan_to_plan(
    plan: &mut ImportPlan,
    logical: &mut Vec<LogicalEntry>,
    root_name: &str,
    scan: &ImportTreeScan,
) {
    plan.folders += 1;
    logical.push(LogicalEntry {
        path: root_name.to_string(),
        is_dir: true,
    });
    for dir in &scan.dirs {
        plan.folders += 1;
        logical.push(LogicalEntry {
            path: rel_join(root_name, &dir.rel_path),
            is_dir: true,
        });
    }
    for file in &scan.files {
        plan.files += 1;
        plan.bytes += file.size as i64;
        logical.push(LogicalEntry {
            path: rel_join(root_name, &file.rel_path),
            is_dir: false,
        });
    }
    plan.empty += scan.empty;
    plan.oversize += scan.oversize;
    plan.ignored += scan.ignored;
    for error in &scan.scan_errors {
        plan_add_error(plan, root_name, error);
    }
    if scan.limit_exceeded {
        plan.limit_exceeded = true;
    }
    plan_check_item_limit(plan);
}

fn add_archive_scan_to_plan(
    plan: &mut ImportPlan,
    logical: &mut Vec<LogicalEntry>,
    archive_path: &Path,
    scan: &ArchiveScan,
    encrypted: bool,
) {
    let root_name = archive_folder_name(archive_path);
    plan.folders += 1;
    logical.push(LogicalEntry {
        path: root_name.clone(),
        is_dir: true,
    });
    plan.ignored += ignored_archive_roots(&scan.entries);
    let strip_root = archive_duplicate_root(&scan.entries, &root_name);
    let mut dirs = BTreeSet::new();
    for entry in scan.entries.iter().filter(|e| !e.is_dir) {
        if ignored_archive_root(&entry.rel_path, false).is_some() {
            continue;
        }
        let rel = strip_archive_root(&entry.rel_path, &strip_root);
        if rel.is_empty() {
            continue;
        }
        match file_eligibility(entry.size, encrypted) {
            FileEligibility::Empty => plan.empty += 1,
            FileEligibility::Oversize => plan.oversize += 1,
            FileEligibility::Upload => {
                plan.files += 1;
                plan.bytes += entry.size as i64;
                logical.push(LogicalEntry {
                    path: rel_join(&root_name, rel),
                    is_dir: false,
                });
                let mut parent = rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                while !parent.is_empty() {
                    if dirs.insert(parent.to_string()) {
                        parent = parent.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
                    } else {
                        break;
                    }
                }
            }
        }
    }
    let mut dirs: Vec<_> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| d.matches('/').count());
    for dir in dirs {
        plan.folders += 1;
        logical.push(LogicalEntry {
            path: rel_join(&root_name, &dir),
            is_dir: true,
        });
    }
    plan_check_item_limit(plan);
}

pub fn plan_import(
    paths: &[PathBuf],
    extract_archives: bool,
    encrypted: bool,
    namespace: &Namespace,
    destination_parent: &str,
) -> ImportPlan {
    let mut plan = ImportPlan::default();
    let mut logical = Vec::new();
    for path in paths {
        if plan.limit_exceeded {
            break;
        }
        let metadata = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                plan_add_error(
                    &mut plan,
                    &path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string()),
                    e,
                );
                continue;
            }
        };
        if metadata.is_dir() {
            let root_name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "folder".into());
            match scan_folder_tree(path, encrypted) {
                Ok(scan) => add_scan_to_plan(&mut plan, &mut logical, &root_name, &scan),
                Err(e) => plan_add_error(&mut plan, &root_name, e),
            }
        } else if extract_archives && archive_format_from_extension(path).is_some() {
            plan.archives += 1;
            match scan_archive(path) {
                Ok(scan) => {
                    add_archive_scan_to_plan(&mut plan, &mut logical, path, &scan, encrypted)
                }
                Err(e) => {
                    plan_add_error(
                        &mut plan,
                        &archive_folder_name(path),
                        format!("cannot read archive ({e}), will upload as a file"),
                    );
                    plan_file(&mut plan, metadata.len(), encrypted);
                    logical.push(LogicalEntry {
                        path: path
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "archive".into()),
                        is_dir: false,
                    });
                }
            }
        } else {
            if archive_format_from_extension(path).is_some() {
                plan.archives += 1;
            }
            if plan_file(&mut plan, metadata.len(), encrypted) {
                logical.push(LogicalEntry {
                    path: path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "file".into()),
                    is_dir: false,
                });
            }
        }
    }
    plan.collisions = analyze_collisions(&logical, namespace, destination_parent);
    plan
}

#[derive(Clone, Debug)]
enum CreatedChild {
    Folder(String),
    File,
}

#[derive(Clone, Debug)]
enum ChildHit {
    Folder(String),
    File,
}

fn child_hit(
    namespace: &Namespace,
    created: &HashMap<(String, String), CreatedChild>,
    parent: &str,
    name: &str,
) -> Option<ChildHit> {
    if let Some(created) = created.get(&(parent.to_string(), name.to_string())) {
        return Some(match created {
            CreatedChild::Folder(id) => ChildHit::Folder(id.clone()),
            CreatedChild::File => ChildHit::File,
        });
    }
    match namespace.find_child(parent, name) {
        Some(EntryRef::Folder(folder)) => Some(ChildHit::Folder(folder.id.clone())),
        Some(EntryRef::File(_)) => Some(ChildHit::File),
        None => None,
    }
}

fn numbered_name(base: &str, is_file: bool, mut taken: impl FnMut(&str) -> bool) -> Option<String> {
    if !taken(base) {
        return Some(base.to_string());
    }
    let (stem, ext) = if is_file {
        match base.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
            _ => (base.to_string(), String::new()),
        }
    } else {
        (base.to_string(), String::new())
    };
    (2..10_000)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !taken(candidate))
}

fn progress_update(
    id: &str,
    phase: ImportPhase,
    total_files: usize,
    completed_files: usize,
    failed_files: usize,
    skipped_files: usize,
    total_bytes: i64,
    completed_bytes: i64,
    active_file: Option<String>,
) -> ImportProgressUpdate {
    ImportProgressUpdate {
        id: id.to_string(),
        phase,
        total_files,
        completed_files,
        failed_files,
        skipped_files,
        total_bytes,
        completed_bytes,
        active_file,
    }
}

fn record_failure(summary: &mut ImportExecutionSummary, path: &str, error: ImportSinkError) {
    summary.error_count += 1;
    if summary.errors.len() < MAX_IMPORT_ERROR_DETAILS {
        summary.errors.push(format!("{path}: {}", error.message));
    }
    if summary.failures.len() < MAX_IMPORT_ERROR_DETAILS {
        summary.failures.push(ImportFailure {
            path: path.to_string(),
            message: error.message,
            code: error.code,
            retryable: error.retryable,
        });
    }
}

fn record_error(
    summary: &mut ImportExecutionSummary,
    path: &str,
    message: impl Into<String>,
    code: &str,
) {
    record_failure(
        summary,
        path,
        ImportSinkError::new(message.into(), code, false),
    );
}

fn emit<F: FnMut(ImportProgressUpdate)>(progress: &mut F, update: ImportProgressUpdate) {
    progress(update);
}

fn ancestor_failed(rel: &str, failed_dirs: &HashSet<String>) -> bool {
    let mut parent = rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    while !parent.is_empty() {
        if failed_dirs.contains(parent) {
            return true;
        }
        parent = parent.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    }
    false
}

fn clean_top_name(name: &str) -> String {
    let cleaned = name.trim().replace(['/', '\\'], "-");
    if cleaned.is_empty() {
        "import".into()
    } else {
        cleaned
    }
}

pub async fn execute_folder_import<S, F>(
    root: &Path,
    top_name: &str,
    parent: &str,
    encrypted: bool,
    folder_policy: FolderCollisionPolicy,
    file_policy: FileCollisionPolicy,
    namespace: &Namespace,
    sink: &mut S,
    mut progress: F,
    id: &str,
) -> Result<ImportExecutionSummary>
where
    S: ImportSink,
    F: FnMut(ImportProgressUpdate),
{
    let mut summary = ImportExecutionSummary::new(id);
    emit(
        &mut progress,
        progress_update(id, ImportPhase::Scanning, 0, 0, 0, 0, 0, 0, None),
    );
    let scan = scan_folder_tree(root, encrypted)?;
    summary.empty = scan.empty;
    summary.oversize = scan.oversize;
    summary.ignored = scan.ignored;
    summary.total_bytes = scan.total_bytes();
    for error in scan.scan_errors {
        summary.error_count += 1;
        if summary.errors.len() < MAX_IMPORT_ERROR_DETAILS {
            summary.errors.push(error);
        }
    }
    if scan.limit_exceeded {
        summary.status = ImportCompletionStatus::Failed;
        record_error(
            &mut summary,
            root_name_display(root),
            "import exceeds the remote item limit",
            "item_limit",
        );
        emit(
            &mut progress,
            progress_update(
                id,
                ImportPhase::Failed,
                scan.files.len(),
                0,
                0,
                0,
                summary.total_bytes,
                0,
                None,
            ),
        );
        return Ok(summary);
    }

    let total_files = scan.files.len();
    let mut completed_files = 0usize;
    let mut failed_files = 0usize;
    let mut skipped_files = 0usize;
    emit(
        &mut progress,
        progress_update(
            id,
            ImportPhase::CreatingFolders,
            total_files,
            0,
            0,
            0,
            summary.total_bytes,
            0,
            None,
        ),
    );

    let mut created: HashMap<(String, String), CreatedChild> = HashMap::new();
    let mut folder_ids: HashMap<String, String> = HashMap::new();
    let mut failed_dirs: HashSet<String> = HashSet::new();
    let top_name = clean_top_name(top_name);
    let root_hit = child_hit(namespace, &created, parent, &top_name);
    let (root_id, root_final_name, root_reused) = match root_hit {
        Some(ChildHit::Folder(existing_id)) if folder_policy == FolderCollisionPolicy::Merge => {
            (existing_id, top_name.clone(), true)
        }
        collision => {
            let chosen = numbered_name(&top_name, false, |candidate| {
                child_hit(namespace, &created, parent, candidate).is_some()
            })
            .ok_or_else(|| anyhow!("no free import folder name for {top_name}"))?;
            if matches!(collision, Some(ChildHit::File))
                && folder_policy == FolderCollisionPolicy::Merge
            {
                record_error(
                    &mut summary,
                    &top_name,
                    "a file with the archive folder name already exists",
                    "name_conflict",
                );
                summary.files_unattempted = total_files;
                emit(
                    &mut progress,
                    progress_update(
                        id,
                        ImportPhase::Completed,
                        total_files,
                        0,
                        0,
                        0,
                        summary.total_bytes,
                        0,
                        None,
                    ),
                );
                return Ok(summary);
            }
            let id_new = wire::new_folder_id();
            created.insert(
                (parent.to_string(), chosen.clone()),
                CreatedChild::Folder(id_new.clone()),
            );
            if let Err(e) = sink.create_folder(&id_new, parent, &chosen).await {
                record_failure(&mut summary, &top_name, e);
                summary.files_unattempted = total_files;
                emit(
                    &mut progress,
                    progress_update(
                        id,
                        ImportPhase::Completed,
                        total_files,
                        0,
                        0,
                        0,
                        summary.total_bytes,
                        0,
                        None,
                    ),
                );
                return Ok(summary);
            }
            summary.folders_created += 1;
            (id_new, chosen, false)
        }
    };
    if root_reused {
        summary.folders_merged += 1;
    }
    let _ = root_final_name;
    folder_ids.insert(String::new(), root_id);

    for dir in &scan.dirs {
        if sink.is_cancelled() {
            summary.status = ImportCompletionStatus::Canceled;
            break;
        }
        if ancestor_failed(&dir.rel_path, &failed_dirs) {
            continue;
        }
        let parent_rel = logical_parent(&dir.rel_path).to_string();
        let Some(parent_id) = folder_ids.get(&parent_rel).cloned() else {
            continue;
        };
        let name = logical_name(&dir.rel_path).to_string();
        let hit = child_hit(namespace, &created, &parent_id, &name);
        match hit {
            Some(ChildHit::Folder(existing_id))
                if folder_policy == FolderCollisionPolicy::Merge =>
            {
                summary.folders_merged += 1;
                folder_ids.insert(dir.rel_path.clone(), existing_id);
            }
            Some(ChildHit::File) if folder_policy == FolderCollisionPolicy::Merge => {
                record_error(
                    &mut summary,
                    &dir.rel_path,
                    "a file with this folder name already exists",
                    "name_conflict",
                );
                failed_dirs.insert(dir.rel_path.clone());
            }
            _ => {
                let chosen = match numbered_name(&name, false, |candidate| {
                    child_hit(namespace, &created, &parent_id, candidate).is_some()
                }) {
                    Some(name) => name,
                    None => {
                        record_error(
                            &mut summary,
                            &dir.rel_path,
                            "no free folder name",
                            "name_conflict",
                        );
                        failed_dirs.insert(dir.rel_path.clone());
                        continue;
                    }
                };
                let folder_id = wire::new_folder_id();
                created.insert(
                    (parent_id.clone(), chosen.clone()),
                    CreatedChild::Folder(folder_id.clone()),
                );
                if let Err(e) = sink.create_folder(&folder_id, &parent_id, &chosen).await {
                    record_failure(&mut summary, &dir.rel_path, e);
                    failed_dirs.insert(dir.rel_path.clone());
                    continue;
                }
                summary.folders_created += 1;
                folder_ids.insert(dir.rel_path.clone(), folder_id);
            }
        }
    }

    emit(
        &mut progress,
        progress_update(
            id,
            ImportPhase::Uploading,
            total_files,
            completed_files,
            failed_files,
            skipped_files,
            summary.total_bytes,
            summary.bytes_uploaded,
            None,
        ),
    );
    for file in &scan.files {
        if sink.is_cancelled() {
            summary.status = ImportCompletionStatus::Canceled;
            summary.files_unattempted += 1;
            break;
        }
        if ancestor_failed(&file.rel_path, &failed_dirs) {
            summary.files_unattempted += 1;
            continue;
        }
        let parent_rel = logical_parent(&file.rel_path).to_string();
        let Some(parent_id) = folder_ids.get(&parent_rel).cloned() else {
            summary.files_unattempted += 1;
            continue;
        };
        let label = rel_join(&top_name, &file.rel_path);
        emit(
            &mut progress,
            progress_update(
                id,
                ImportPhase::Uploading,
                total_files,
                completed_files,
                failed_files,
                skipped_files,
                summary.total_bytes,
                summary.bytes_uploaded,
                Some(label.clone()),
            ),
        );
        let name = logical_name(&file.rel_path).to_string();
        let collision = child_hit(namespace, &created, &parent_id, &name);
        let final_name = if collision.is_some() {
            match file_policy {
                FileCollisionPolicy::Skip => {
                    summary.conflicts_skipped += 1;
                    summary.files_skipped += 1;
                    skipped_files += 1;
                    emit(
                        &mut progress,
                        progress_update(
                            id,
                            ImportPhase::Uploading,
                            total_files,
                            completed_files,
                            failed_files,
                            skipped_files,
                            summary.total_bytes,
                            summary.bytes_uploaded,
                            None,
                        ),
                    );
                    continue;
                }
                FileCollisionPolicy::KeepBoth => match numbered_name(&name, true, |candidate| {
                    child_hit(namespace, &created, &parent_id, candidate).is_some()
                }) {
                    Some(name) => name,
                    None => {
                        record_error(
                            &mut summary,
                            &file.rel_path,
                            "no free file name",
                            "name_conflict",
                        );
                        summary.files_failed += 1;
                        failed_files += 1;
                        continue;
                    }
                },
            }
        } else {
            name
        };
        created.insert((parent_id.clone(), final_name.clone()), CreatedChild::File);
        match sink
            .upload_file(&file.local_path, &parent_id, &final_name, &label)
            .await
        {
            Ok(()) => {
                summary.files_uploaded += 1;
                summary.bytes_uploaded += file.size as i64;
                completed_files += 1;
            }
            Err(e) => {
                if e.code == "canceled" {
                    summary.status = ImportCompletionStatus::Canceled;
                }
                record_failure(&mut summary, &file.rel_path, e);
                summary.files_failed += 1;
                failed_files += 1;
            }
        }
        emit(
            &mut progress,
            progress_update(
                id,
                ImportPhase::Uploading,
                total_files,
                completed_files,
                failed_files,
                skipped_files,
                summary.total_bytes,
                summary.bytes_uploaded,
                None,
            ),
        );
        if summary.status == ImportCompletionStatus::Canceled {
            break;
        }
    }
    if summary.status == ImportCompletionStatus::Canceled {
        let settled = completed_files + failed_files + skipped_files + summary.files_unattempted;
        summary.files_unattempted += total_files.saturating_sub(settled);
    }
    emit(
        &mut progress,
        progress_update(
            id,
            if summary.status == ImportCompletionStatus::Canceled {
                ImportPhase::Failed
            } else {
                ImportPhase::Completed
            },
            total_files,
            completed_files,
            failed_files,
            skipped_files,
            summary.total_bytes,
            summary.bytes_uploaded,
            None,
        ),
    );
    Ok(summary)
}

fn root_name_display(root: &Path) -> &str {
    root.file_name()
        .map(|n| n.to_str().unwrap_or("import"))
        .unwrap_or("import")
}

pub async fn execute_file_import<S, F>(
    path: &Path,
    parent: &str,
    encrypted: bool,
    file_policy: FileCollisionPolicy,
    namespace: &Namespace,
    sink: &mut S,
    mut progress: F,
    id: &str,
) -> Result<ImportExecutionSummary>
where
    S: ImportSink,
    F: FnMut(ImportProgressUpdate),
{
    let mut summary = ImportExecutionSummary::new(id);
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let metadata = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
    let size = metadata.len();
    match file_eligibility(size, encrypted) {
        FileEligibility::Empty => {
            summary.empty = 1;
            summary.files_skipped = 1;
            emit(
                &mut progress,
                progress_update(id, ImportPhase::Completed, 0, 0, 0, 1, 0, 0, None),
            );
            return Ok(summary);
        }
        FileEligibility::Oversize => {
            summary.oversize = 1;
            summary.files_skipped = 1;
            emit(
                &mut progress,
                progress_update(id, ImportPhase::Completed, 0, 0, 0, 1, 0, 0, None),
            );
            return Ok(summary);
        }
        FileEligibility::Upload => {}
    }
    summary.total_bytes = size as i64;
    emit(
        &mut progress,
        progress_update(
            id,
            ImportPhase::Uploading,
            1,
            0,
            0,
            0,
            summary.total_bytes,
            0,
            Some(name.clone()),
        ),
    );
    let mut created = HashMap::new();
    let collision = child_hit(namespace, &created, parent, &name);
    let final_name = if collision.is_some() {
        match file_policy {
            FileCollisionPolicy::Skip => {
                summary.conflicts_skipped = 1;
                summary.files_skipped = 1;
                emit(
                    &mut progress,
                    progress_update(
                        id,
                        ImportPhase::Completed,
                        1,
                        0,
                        0,
                        1,
                        summary.total_bytes,
                        0,
                        None,
                    ),
                );
                return Ok(summary);
            }
            FileCollisionPolicy::KeepBoth => numbered_name(&name, true, |candidate| {
                child_hit(namespace, &created, parent, candidate).is_some()
            })
            .ok_or_else(|| anyhow!("no free file name for {name}"))?,
        }
    } else {
        name.clone()
    };
    created.insert((parent.to_string(), final_name.clone()), CreatedChild::File);
    match sink.upload_file(path, parent, &final_name, &name).await {
        Ok(()) => {
            summary.files_uploaded = 1;
            summary.bytes_uploaded = size as i64;
            emit(
                &mut progress,
                progress_update(
                    id,
                    ImportPhase::Completed,
                    1,
                    1,
                    0,
                    0,
                    summary.total_bytes,
                    summary.bytes_uploaded,
                    None,
                ),
            );
        }
        Err(e) => {
            record_failure(&mut summary, &name, e);
            summary.files_failed = 1;
            emit(
                &mut progress,
                progress_update(
                    id,
                    ImportPhase::Completed,
                    1,
                    0,
                    1,
                    0,
                    summary.total_bytes,
                    0,
                    None,
                ),
            );
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops;
    use std::sync::{Arc, Mutex};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("tdrive-archive-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct MockSink {
        folders: Arc<Mutex<Vec<(String, String, String)>>>,
        files: Arc<Mutex<Vec<(PathBuf, String, String)>>>,
        fail_files: HashSet<String>,
    }

    impl ImportSink for MockSink {
        fn create_folder(
            &mut self,
            id: &str,
            parent: &str,
            name: &str,
        ) -> impl std::future::Future<Output = Result<(), ImportSinkError>> + Send {
            self.folders.lock().unwrap().push((
                id.to_string(),
                parent.to_string(),
                name.to_string(),
            ));
            std::future::ready(Ok(()))
        }

        fn upload_file(
            &mut self,
            path: &Path,
            parent: &str,
            name: &str,
            _label: &str,
        ) -> impl std::future::Future<Output = Result<(), ImportSinkError>> + Send {
            let result = if self.fail_files.contains(name) {
                Err(ImportSinkError::new(
                    "mock upload failure",
                    "temporary_failure",
                    true,
                ))
            } else {
                self.files.lock().unwrap().push((
                    path.to_path_buf(),
                    parent.to_string(),
                    name.to_string(),
                ));
                Ok(())
            };
            std::future::ready(result)
        }
    }

    fn namespace_with_folder(parent: &str, id: &str, name: &str) -> Namespace {
        let mut ns = Namespace::new();
        let op = ops::mkdir_with_id(id, parent, name);
        assert!(ns.apply_message(1, &wire::format(&op)));
        ns
    }

    fn write_source_tree(root: &Path) {
        fs::create_dir_all(root.join("docs/nested")).unwrap();
        fs::write(root.join("readme.txt"), b"readme").unwrap();
        fs::write(root.join("docs/a.txt"), b"aaa").unwrap();
        fs::write(root.join("docs/nested/b.bin"), b"bbbb").unwrap();
    }

    fn make_zip(path: &Path, root: &Path) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.add_directory("docs/", options).unwrap();
        zip.add_directory("docs/nested/", options).unwrap();
        for rel in ["readme.txt", "docs/a.txt", "docs/nested/b.bin"] {
            zip.start_file(rel, options).unwrap();
            zip.write_all(&fs::read(root.join(rel)).unwrap()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn make_tar(path: &Path, root: &Path, gzip: bool) {
        let file = File::create(path).unwrap();
        if gzip {
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut tar = tar::Builder::new(encoder);
            tar.append_dir_all("docs", root.join("docs")).unwrap();
            tar.append_path_with_name(root.join("readme.txt"), "readme.txt")
                .unwrap();
            let encoder = tar.into_inner().unwrap();
            encoder.finish().unwrap();
        } else {
            let mut tar = tar::Builder::new(file);
            tar.append_dir_all("docs", root.join("docs")).unwrap();
            tar.append_path_with_name(root.join("readme.txt"), "readme.txt")
                .unwrap();
            tar.finish().unwrap();
        }
    }

    #[test]
    fn detects_format_by_extension_and_magic() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        write_source_tree(&source);
        let zip_path = temp.path().join("tree.zip");
        make_zip(&zip_path, &source);
        assert_eq!(
            detect_archive_format(&zip_path).unwrap(),
            ArchiveFormat::Zip
        );

        let misnamed = temp.path().join("tree.tar");
        fs::copy(&zip_path, &misnamed).unwrap();
        assert!(detect_archive_format(&misnamed).is_err());

        let magic_only = temp.path().join("archive.bin");
        fs::copy(&zip_path, &magic_only).unwrap();
        assert_eq!(
            detect_archive_format(&magic_only).unwrap(),
            ArchiveFormat::Zip
        );
    }

    #[test]
    fn zip_slip_paths_are_rejected() {
        assert!(sanitize_archive_path("../evil").is_err());
        assert!(sanitize_archive_path("a/../../evil").is_err());
        assert!(sanitize_archive_path("/tmp/evil").is_err());
        assert!(sanitize_archive_path("C:/tmp/evil").is_err());
        assert_eq!(sanitize_archive_path("a/./b").unwrap(), "a/b");

        let temp = TempDir::new();
        let zip_path = temp.path().join("evil.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("../evil.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"evil").unwrap();
        zip.start_file("safe.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"safe").unwrap();
        zip.finish().unwrap();

        let scan = scan_archive(&zip_path).unwrap();
        assert_eq!(scan.unsafe_entries.len(), 1);
        let extraction = extract_archive_to_staging(&zip_path, temp.path(), false).unwrap();
        assert_eq!(extraction.files, 1);
        assert_eq!(fs::read(extraction.dir.join("safe.txt")).unwrap(), b"safe");
        assert!(!temp.path().join("evil.txt").exists());
        assert!(!extraction.dir.join("evil.txt").exists());
        let plan = plan_import(&[zip_path], true, false, &Namespace::new(), "");
        assert_eq!(plan.files, 1);
        assert_eq!(plan.bytes, 4);
        assert_eq!(plan.error_count, 0);
        fs::remove_dir_all(extraction.dir).unwrap();
    }

    #[test]
    fn extraction_preserves_duplicate_entries_and_accounts_empty_files() {
        let temp = TempDir::new();
        let tar_path = temp.path().join("duplicates.tar");
        let file = File::create(&tar_path).unwrap();
        let mut tar = tar::Builder::new(file);
        let one = temp.path().join("one.bin");
        let two = temp.path().join("two.bin");
        let empty = temp.path().join("empty.bin");
        fs::write(&one, b"one").unwrap();
        fs::write(&two, b"two").unwrap();
        fs::write(&empty, b"").unwrap();
        tar.append_path_with_name(&one, "a.txt").unwrap();
        tar.append_path_with_name(&two, "a.txt").unwrap();
        tar.append_path_with_name(&empty, "empty.txt").unwrap();
        tar.finish().unwrap();

        let extraction = extract_archive_to_staging(&tar_path, temp.path(), false).unwrap();
        assert_eq!(extraction.files, 2);
        assert_eq!(extraction.empty, 1);
        assert_eq!(fs::read(extraction.dir.join("a.txt")).unwrap(), b"one");
        assert_eq!(fs::read(extraction.dir.join("a (2).txt")).unwrap(), b"two");
        assert!(!extraction.dir.join("empty.txt").exists());
        fs::remove_dir_all(extraction.dir).unwrap();
    }

    #[test]
    fn folder_scan_accounts_empty_ignored_and_oversize() {
        let temp = TempDir::new();
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("empty.txt"), b"").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), b"x").unwrap();
        let huge = File::create(root.join("huge.bin")).unwrap();
        huge.set_len(IMPORT_FILE_MAX_BYTES as u64 + 1).unwrap();
        let scan = scan_folder_tree(&root, false).unwrap();
        assert_eq!(scan.empty, 1);
        assert_eq!(scan.oversize, 1);
        assert_eq!(scan.ignored, 1);
        assert!(scan.files.is_empty());
    }

    #[test]
    fn plan_reports_counts_and_collisions() {
        let temp = TempDir::new();
        let root = temp.path().join("Photos");
        fs::create_dir_all(root.join("2024")).unwrap();
        fs::write(root.join("2024/a.jpg"), b"123").unwrap();
        fs::write(root.join("empty"), b"").unwrap();
        let ns = namespace_with_folder("", "d:photos", "Photos");
        let plan = plan_import(&[root], true, false, &ns, "");
        assert_eq!(plan.files, 1);
        assert_eq!(plan.folders, 2);
        assert_eq!(plan.bytes, 3);
        assert_eq!(plan.empty, 1);
        assert_eq!(plan.collisions.folder_collisions, 1);
        assert_eq!(plan.collisions.samples[0].path, "Photos");
    }

    #[tokio::test]
    async fn execute_folder_import_creates_tree_and_uploads() {
        let temp = TempDir::new();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        write_source_tree(&root);
        let ns = Namespace::new();
        let mut sink = MockSink::default();
        let mut events = Vec::new();
        let summary = execute_folder_import(
            &root,
            "root",
            "",
            false,
            FolderCollisionPolicy::Numbered,
            FileCollisionPolicy::KeepBoth,
            &ns,
            &mut sink,
            |u| events.push(u),
            "import-test",
        )
        .await
        .unwrap();
        assert_eq!(summary.files_uploaded, 3);
        assert_eq!(summary.folders_created, 3);
        assert_eq!(sink.files.lock().unwrap().len(), 3);
        assert!(
            sink.folders
                .lock()
                .unwrap()
                .iter()
                .any(|(_, _, n)| n == "docs")
        );
        assert!(
            events
                .iter()
                .any(|e| e.phase == ImportPhase::Uploading && e.total_files == 3)
        );
        assert_eq!(events.last().unwrap().phase, ImportPhase::Completed);
    }

    #[tokio::test]
    async fn numbered_folder_policy_avoids_collision() {
        let temp = TempDir::new();
        let root = temp.path().join("Photos");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        let ns = namespace_with_folder("", "d:existing", "Photos");
        let mut sink = MockSink::default();
        let summary = execute_folder_import(
            &root,
            "Photos",
            "",
            false,
            FolderCollisionPolicy::Numbered,
            FileCollisionPolicy::KeepBoth,
            &ns,
            &mut sink,
            |_| {},
            "import-test",
        )
        .await
        .unwrap();
        assert_eq!(summary.folders_created, 1);
        assert_eq!(summary.folders_merged, 0);
        assert_eq!(sink.folders.lock().unwrap()[0].2, "Photos (2)");
    }

    #[tokio::test]
    async fn merge_policy_reuses_matching_folders() {
        let temp = TempDir::new();
        let root = temp.path().join("Photos");
        fs::create_dir_all(root.join("2024")).unwrap();
        fs::write(root.join("2024/a.txt"), b"a").unwrap();
        let mut ns = namespace_with_folder("", "d:photos", "Photos");
        let nested = ops::mkdir_with_id("d:2024", "d:photos", "2024");
        assert!(ns.apply_message(2, &wire::format(&nested)));
        let mut sink = MockSink::default();
        let summary = execute_folder_import(
            &root,
            "Photos",
            "",
            false,
            FolderCollisionPolicy::Merge,
            FileCollisionPolicy::KeepBoth,
            &ns,
            &mut sink,
            |_| {},
            "import-test",
        )
        .await
        .unwrap();
        assert_eq!(summary.folders_created, 0);
        assert_eq!(summary.folders_merged, 2);
        assert_eq!(sink.files.lock().unwrap()[0].1, "d:2024");
    }

    #[tokio::test]
    async fn skip_file_policy_skips_matching_names() {
        let temp = TempDir::new();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::write(root.join("b.txt"), b"b").unwrap();
        let mut ns = namespace_with_folder("d:dest", "d:root", "root");
        let file_op = ops::file_upload("d:root", "a.txt", 1, false, 0, "upload-a");
        assert!(ns.apply_message(2, &wire::format(&file_op)));
        let mut sink = MockSink::default();
        let summary = execute_folder_import(
            &root,
            "root",
            "d:dest",
            false,
            FolderCollisionPolicy::Merge,
            FileCollisionPolicy::Skip,
            &ns,
            &mut sink,
            |_| {},
            "import-test",
        )
        .await
        .unwrap();
        assert_eq!(summary.conflicts_skipped, 1);
        assert_eq!(summary.files_uploaded, 1);
        let files = sink.files.lock().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].2, "b.txt");
    }

    #[tokio::test]
    async fn keep_both_file_policy_numbers_matching_names() {
        let temp = TempDir::new();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        let mut ns = namespace_with_folder("d:dest", "d:root", "root");
        let file_op = ops::file_upload("d:root", "a.txt", 1, false, 0, "upload-a");
        assert!(ns.apply_message(2, &wire::format(&file_op)));
        let mut sink = MockSink::default();
        let summary = execute_folder_import(
            &root,
            "root",
            "d:dest",
            false,
            FolderCollisionPolicy::Merge,
            FileCollisionPolicy::KeepBoth,
            &ns,
            &mut sink,
            |_| {},
            "import-test",
        )
        .await
        .unwrap();
        assert_eq!(summary.files_uploaded, 1);
        assert_eq!(sink.files.lock().unwrap()[0].2, "a (2).txt");
    }

    #[tokio::test]
    async fn per_file_failures_are_recorded_as_retryable() {
        let temp = TempDir::new();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("bad.txt"), b"bad").unwrap();
        fs::write(root.join("good.txt"), b"good").unwrap();
        let ns = Namespace::new();
        let mut sink = MockSink {
            fail_files: ["bad.txt".to_string()].into_iter().collect(),
            ..MockSink::default()
        };
        let summary = execute_folder_import(
            &root,
            "root",
            "",
            false,
            FolderCollisionPolicy::Numbered,
            FileCollisionPolicy::KeepBoth,
            &ns,
            &mut sink,
            |_| {},
            "import-test",
        )
        .await
        .unwrap();
        assert_eq!(summary.files_uploaded, 1);
        assert_eq!(summary.files_failed, 1);
        assert_eq!(summary.failures[0].code, "temporary_failure");
        assert!(summary.failures[0].retryable);
    }

    async fn roundtrip_archive(archive_path: &Path, staging: &Path) {
        let extraction = extract_archive_to_staging(archive_path, staging, false).unwrap();
        assert_eq!(extraction.files, 3);
        assert_eq!(extraction.bytes, 13);
        let ns = Namespace::new();
        let mut sink = MockSink::default();
        let summary = execute_folder_import(
            &extraction.dir,
            &archive_folder_name(archive_path),
            "",
            false,
            FolderCollisionPolicy::Numbered,
            FileCollisionPolicy::KeepBoth,
            &ns,
            &mut sink,
            |_| {},
            "roundtrip",
        )
        .await
        .unwrap();
        assert_eq!(summary.files_uploaded, 3);
        let files = sink.files.lock().unwrap();
        let mut contents: Vec<Vec<u8>> =
            files.iter().map(|(p, _, _)| fs::read(p).unwrap()).collect();
        contents.sort();
        drop(files);
        let _ = fs::remove_dir_all(&extraction.dir);
        assert_eq!(
            contents,
            vec![b"aaa".to_vec(), b"bbbb".to_vec(), b"readme".to_vec()]
        );
    }

    #[tokio::test]
    async fn zip_tar_and_tgz_roundtrip_through_plan_extract_execute() {
        let temp = TempDir::new();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        write_source_tree(&source);
        for (name, make) in [
            ("tree.zip", make_zip as fn(&Path, &Path)),
            ("tree.tar", |p, r| make_tar(p, r, false)),
            ("tree.tgz", |p, r| make_tar(p, r, true)),
        ] {
            let archive = temp.path().join(name);
            make(&archive, &source);
            let scan = scan_archive(&archive).unwrap();
            assert!(scan.unsafe_entries.is_empty(), "{name}");
            let plan = plan_import(
                std::slice::from_ref(&archive),
                true,
                false,
                &Namespace::new(),
                "",
            );
            assert_eq!(plan.files, 3, "{name}: {plan:?}");
            assert_eq!(plan.bytes, 13, "{name}: {plan:?}");
            roundtrip_archive(&archive, temp.path()).await;
        }
    }
}
