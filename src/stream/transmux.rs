//! ffmpeg/ffprobe discovery and copy-only HLS transmuxing.
//!
//! The transmux path never re-encodes (`-c copy`). It is intended for
//! containers browsers cannot open directly (Matroska, MPEG-TS, AVI, FLV,
//! ASF/WMV) when the elementary streams are already copy-compatible. The
//! explicit stream mapping drops embedded subtitles/data and unsupported
//! audio codecs such as MP3, DTS, TrueHD, Opus and Vorbis rather than
//! transcoding them.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const HLS_CACHE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Process execution is abstracted so detection, probing and argument
/// construction are testable without spawning a real ffmpeg.
pub trait ProcessRunner: Send + Sync {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        current_dir: Option<&Path>,
    ) -> io::Result<ProcessOutput>;
}

pub struct SystemRunner;

impl ProcessRunner for SystemRunner {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        current_dir: Option<&Path>,
    ) -> io::Result<ProcessOutput> {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(dir) = current_dir {
            cmd.current_dir(dir);
        }
        let out = cmd.output()?;
        Ok(ProcessOutput {
            success: out.status.success(),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

#[derive(Debug, Clone)]
pub struct FfmpegTool {
    pub ffmpeg: PathBuf,
    pub ffprobe: Option<PathBuf>,
}

fn executable_names(base: &str) -> Vec<String> {
    if cfg!(windows) {
        vec![format!("{base}.exe"), base.to_string()]
    } else {
        vec![base.to_string()]
    }
}

fn find_in_dirs(dirs: &[PathBuf], base: &str) -> Option<PathBuf> {
    for dir in dirs {
        for name in executable_names(base) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn companion(tool: &Path, dirs: &[PathBuf], base: &str) -> Option<PathBuf> {
    if let Some(dir) = tool.parent() {
        for name in executable_names(base) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    find_in_dirs(dirs, base)
}

impl FfmpegTool {
    /// Detect ffmpeg on PATH first, then next to the application binary.
    pub fn detect(runner: &dyn ProcessRunner) -> Option<Self> {
        let path_entries: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|v| std::env::split_paths(&v).collect())
            .unwrap_or_default();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        Self::detect_with(&path_entries, exe_dir.as_deref(), runner)
    }

    /// Detection split from the environment for tests. A candidate only
    /// counts when `-version` executes successfully.
    pub fn detect_with(
        path_entries: &[PathBuf],
        exe_dir: Option<&Path>,
        runner: &dyn ProcessRunner,
    ) -> Option<Self> {
        let mut candidates = Vec::new();
        if let Some(p) = find_in_dirs(path_entries, "ffmpeg") {
            candidates.push(p);
        }
        if let Some(dir) = exe_dir {
            for name in executable_names("ffmpeg") {
                let p = dir.join(name);
                if p.is_file() && !candidates.contains(&p) {
                    candidates.push(p);
                }
            }
        }
        for ffmpeg in candidates {
            let args = vec!["-version".to_string()];
            if runner
                .run(&ffmpeg, &args, None)
                .map(|out| out.success)
                .unwrap_or(false)
            {
                let ffprobe = companion(&ffmpeg, path_entries, "ffprobe");
                return Some(Self { ffmpeg, ffprobe });
            }
        }
        None
    }
}

pub fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Containers browser video elements commonly play directly.
pub fn direct_container(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "mp4" | "m4v" | "mov" | "webm" | "ogv"
    )
}

/// Containers for which the copy-only transmux path is meaningful.
pub fn transmux_container(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "mkv" | "mk3d" | "ts" | "m2ts" | "avi" | "flv" | "wmv"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeStream {
    pub index: usize,
    pub codec_type: String,
    pub codec_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub streams: Vec<ProbeStream>,
    pub bit_rate: Option<u64>,
}

#[derive(Deserialize)]
struct RawProbe {
    #[serde(default)]
    streams: Vec<RawStream>,
    #[serde(default)]
    format: RawFormat,
}

#[derive(Deserialize)]
struct RawStream {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    codec_type: String,
    #[serde(default)]
    codec_name: String,
}

#[derive(Deserialize, Default)]
struct RawFormat {
    bit_rate: Option<String>,
}

pub fn parse_probe(json: &[u8]) -> Result<Probe> {
    let raw: RawProbe = serde_json::from_slice(json).context("ffprobe json")?;
    Ok(Probe {
        streams: raw
            .streams
            .into_iter()
            .map(|s| ProbeStream {
                index: s.index,
                codec_type: s.codec_type,
                codec_name: s.codec_name,
            })
            .collect(),
        bit_rate: raw.format.bit_rate.and_then(|v| v.parse().ok()),
    })
}

/// Copy-compatible video codecs for browser fMP4/HLS.
fn copy_video(codec: &str) -> bool {
    matches!(codec, "h264" | "hevc")
}

/// Copy-compatible audio codecs for browser fMP4/HLS. MP3, DTS, TrueHD,
/// Opus and Vorbis are deliberately absent: this path never re-encodes.
fn copy_audio(codec: &str) -> bool {
    matches!(codec, "aac" | "ac3" | "eac3" | "flac" | "alac")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransmuxPlan {
    pub video_map: String,
    pub audio_map: Option<String>,
}

impl TransmuxPlan {
    /// ffprobe-less fallback: first video plus optional first audio. The
    /// ffmpeg copy step still fails fast if those streams cannot be copied.
    pub fn auto() -> Self {
        Self {
            video_map: "0:v:0".into(),
            audio_map: Some("0:a:0?".into()),
        }
    }
}

/// Pick the first copy-compatible video and audio streams by absolute
/// ffmpeg stream index. Unsupported audio/subtitle streams are omitted.
pub fn plan_from_probe(probe: &Probe) -> Option<TransmuxPlan> {
    let video = probe
        .streams
        .iter()
        .find(|s| s.codec_type == "video" && copy_video(&s.codec_name))?;
    let audio = probe
        .streams
        .iter()
        .find(|s| s.codec_type == "audio" && copy_audio(&s.codec_name));
    Some(TransmuxPlan {
        video_map: format!("0:{}", video.index),
        audio_map: audio.map(|a| format!("0:{}", a.index)),
    })
}

pub fn probe_input(
    tool: &FfmpegTool,
    runner: &dyn ProcessRunner,
    input: &str,
) -> Result<Option<Probe>> {
    let Some(ffprobe) = &tool.ffprobe else {
        return Ok(None);
    };
    let args = vec![
        "-v".into(),
        "error".into(),
        "-print_format".into(),
        "json".into(),
        "-show_streams".into(),
        "-show_format".into(),
        input.into(),
    ];
    let out = runner.run(ffprobe, &args, None)?;
    if !out.success {
        bail!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_probe(&out.stdout).map(Some)
}

/// Arguments for copy-only fMP4 HLS. Paths are relative because the process
/// runs with the output directory as its cwd; that keeps playlist URIs
/// relative and portable when the cache directory moves.
pub fn hls_args(input: &str, plan: &TransmuxPlan) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        input.into(),
        "-map".into(),
        plan.video_map.clone(),
    ];
    if let Some(audio) = &plan.audio_map {
        args.push("-map".into());
        args.push(audio.clone());
    }
    args.extend([
        "-c".into(),
        "copy".into(),
        "-sn".into(),
        "-dn".into(),
        "-f".into(),
        "hls".into(),
        "-hls_time".into(),
        "6".into(),
        "-hls_list_size".into(),
        "0".into(),
        "-hls_playlist_type".into(),
        "event".into(),
        "-hls_segment_type".into(),
        "fmp4".into(),
        "-hls_fmp4_init_filename".into(),
        "init.mp4".into(),
        "-hls_segment_filename".into(),
        "seg_%05d.m4s".into(),
        "media.m3u8".into(),
    ]);
    args
}

pub fn run_transmux(
    tool: &FfmpegTool,
    runner: &dyn ProcessRunner,
    input: &str,
    output_dir: &Path,
    plan: &TransmuxPlan,
) -> Result<()> {
    let args = hls_args(input, plan);
    let out = runner.run(&tool.ffmpeg, &args, Some(output_dir))?;
    if !out.success {
        bail!(
            "ffmpeg transmux failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Single-variant master playlist. ffmpeg writes `media.m3u8`; this wrapper
/// is stable enough for players that require a master URI.
pub fn generate_master_playlist(bit_rate: Option<u64>) -> String {
    let bandwidth = bit_rate.unwrap_or(1_000_000).clamp(100_000, 200_000_000);
    format!("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-STREAM-INF:BANDWIDTH={bandwidth}\nmedia.m3u8\n")
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CacheMeta {
    size: u64,
    last_access: u64,
}

/// Bounded on-disk cache for completed HLS transmuxes, keyed by stable
/// content identity. In-progress directories are not counted; completed
/// directories evict least-recently-used siblings.
pub struct HlsCache {
    root: PathBuf,
    capacity: u64,
    entries: Mutex<HashMap<String, CacheMeta>>,
}

/// Monotonic, restart-comparable access counter. Wall-clock seconds are too
/// coarse for quick prepare/touch/finalize sequences, so each second reserves
/// about one million monotonic sub-ticks.
fn access_tick() -> u64 {
    static TICK: Mutex<u64> = Mutex::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        << 20;
    let mut tick = TICK.lock().unwrap();
    *tick = (*tick + 1).max(now);
    *tick
}

fn tree_size(dir: &Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                total += tree_size(&p);
            } else if let Ok(m) = p.metadata() {
                total += m.len();
            }
        }
    }
    total
}

impl HlsCache {
    pub fn load(root: PathBuf, capacity: u64) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        let index = root.join("index.json");
        let entries = std::fs::read_to_string(&index)
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, CacheMeta>>(&s).ok())
            .unwrap_or_default();
        let cache = Self {
            root,
            capacity,
            entries: Mutex::new(entries),
        };
        cache.evict();
        Ok(cache)
    }

    pub fn dir(&self, key: &str) -> PathBuf {
        self.root.join(key)
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn save_index(&self) {
        let entries = self.entries.lock().unwrap();
        if let Ok(json) = serde_json::to_string_pretty(&*entries) {
            let _ = std::fs::write(self.index_path(), json);
        }
    }

    pub fn complete(&self, key: &str) -> bool {
        self.dir(key).join(".complete").is_file()
            && self.dir(key).join("master.m3u8").is_file()
            && self.dir(key).join("media.m3u8").is_file()
    }

    /// Create a fresh output directory and pre-write the master playlist so
    /// progressive playback can begin once ffmpeg emits its first segment.
    pub fn prepare(&self, key: &str, bit_rate: Option<u64>) -> Result<PathBuf> {
        let dir = self.dir(key);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("master.m3u8"), generate_master_playlist(bit_rate))?;
        Ok(dir)
    }

    pub fn abandon(&self, key: &str) {
        let dir = self.dir(key);
        if dir.starts_with(&self.root) && dir.exists() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    pub fn finalize(&self, key: &str) -> Result<()> {
        let dir = self.dir(key);
        std::fs::write(dir.join(".complete"), b"ok")?;
        let size = tree_size(&dir);
        self.entries.lock().unwrap().insert(
            key.to_string(),
            CacheMeta {
                size,
                last_access: access_tick(),
            },
        );
        self.evict();
        self.save_index();
        Ok(())
    }

    pub fn touch(&self, key: &str) {
        if let Some(meta) = self.entries.lock().unwrap().get_mut(key) {
            meta.last_access = access_tick();
        }
    }

    fn evict(&self) {
        let mut entries = self.entries.lock().unwrap();
        let mut total: u64 = entries.values().map(|m| m.size).sum();
        while total > self.capacity {
            let Some((oldest, _)) = entries
                .iter()
                .min_by_key(|(_, meta)| meta.last_access)
                .map(|(k, m)| (k.clone(), m.clone()))
            else {
                break;
            };
            let Some(meta) = entries.remove(&oldest) else {
                break;
            };
            let dir = self.dir(&oldest);
            if dir.starts_with(&self.root) && dir.exists() {
                let _ = std::fs::remove_dir_all(dir);
            }
            total = total.saturating_sub(meta.size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    struct MockRunner {
        outputs: StdMutex<Vec<ProcessOutput>>,
        calls: StdMutex<Vec<(PathBuf, Vec<String>, Option<PathBuf>)>>,
    }

    impl MockRunner {
        fn new(outputs: Vec<ProcessOutput>) -> Self {
            Self {
                outputs: StdMutex::new(outputs),
                calls: StdMutex::new(Vec::new()),
            }
        }
    }

    impl ProcessRunner for MockRunner {
        fn run(
            &self,
            program: &Path,
            args: &[String],
            current_dir: Option<&Path>,
        ) -> io::Result<ProcessOutput> {
            self.calls.lock().unwrap().push((
                program.to_path_buf(),
                args.to_vec(),
                current_dir.map(|p| p.to_path_buf()),
            ));
            Ok(self.outputs.lock().unwrap().pop().unwrap_or(ProcessOutput {
                success: true,
                stdout: b"ffmpeg version test".to_vec(),
                stderr: Vec::new(),
            }))
        }
    }

    fn tempdir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tdrive-transmux-test-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detection_prefers_path_then_bundled() {
        let root = tempdir("detect");
        let path_dir = root.join("path");
        let exe_dir = root.join("exe");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&exe_dir).unwrap();
        let ffmpeg_name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };
        let path_ff = path_dir.join(ffmpeg_name);
        let bundled_ff = exe_dir.join(ffmpeg_name);
        std::fs::write(&path_ff, b"x").unwrap();
        std::fs::write(&bundled_ff, b"x").unwrap();
        let runner = MockRunner::new(Vec::new());
        let tool = FfmpegTool::detect_with(&[path_dir], Some(&exe_dir), &runner).unwrap();
        assert_eq!(tool.ffmpeg, path_ff);
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls[0].1, vec!["-version".to_string()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn detection_uses_bundled_when_path_is_absent() {
        let root = tempdir("bundled");
        let exe_dir = root.join("exe");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let ffmpeg_name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };
        let bundled_ff = exe_dir.join(ffmpeg_name);
        std::fs::write(&bundled_ff, b"x").unwrap();
        let runner = MockRunner::new(Vec::new());
        let tool = FfmpegTool::detect_with(&[], Some(&exe_dir), &runner).unwrap();
        assert_eq!(tool.ffmpeg, bundled_ff);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn probe_plan_selects_copy_compatible_and_drops_unsupported() {
        let probe = parse_probe(
            br#"{"streams":[
              {"index":0,"codec_type":"video","codec_name":"h264"},
              {"index":1,"codec_type":"audio","codec_name":"truehd"},
              {"index":2,"codec_type":"audio","codec_name":"aac"},
              {"index":3,"codec_type":"subtitle","codec_name":"subrip"}
            ],"format":{"bit_rate":"4500000","duration":"12.5"}}"#,
        )
        .unwrap();
        assert_eq!(probe.bit_rate, Some(4_500_000));
        let plan = plan_from_probe(&probe).unwrap();
        assert_eq!(plan.video_map, "0:0");
        assert_eq!(plan.audio_map.as_deref(), Some("0:2"));
    }

    #[test]
    fn probe_plan_rejects_non_copy_video() {
        let probe =
            parse_probe(br#"{"streams":[{"index":0,"codec_type":"video","codec_name":"vp9"}]}"#)
                .unwrap();
        assert!(plan_from_probe(&probe).is_none());
    }

    #[test]
    fn hls_args_are_copy_only_fmp4() {
        let args = hls_args(
            "http://127.0.0.1:99/stream/tok/movie.mkv",
            &TransmuxPlan {
                video_map: "0:0".into(),
                audio_map: Some("0:2".into()),
            },
        );
        let joined = args.join(" ");
        assert!(joined.contains("-c copy"));
        assert!(joined.contains("-hls_segment_type fmp4"));
        assert!(joined.contains("-hls_fmp4_init_filename init.mp4"));
        assert!(joined.contains("-map 0:0 -map 0:2"));
        assert!(!joined.contains("libx264"));
        assert!(args.last().is_some_and(|a| a == "media.m3u8"));
    }

    #[test]
    fn master_playlist_generation_is_single_variant_hls() {
        let playlist = generate_master_playlist(Some(4_500_000));
        assert_eq!(
            playlist,
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-STREAM-INF:BANDWIDTH=4500000\nmedia.m3u8\n"
        );
    }

    #[test]
    fn hls_cache_evicts_lru_to_capacity() {
        let root = tempdir("cache");
        let cache = HlsCache::load(root.clone(), 1000).unwrap();
        for key in ["a", "b"] {
            let dir = cache.prepare(key, None).unwrap();
            std::fs::write(dir.join("media.m3u8"), vec![0u8; 300]).unwrap();
            cache.finalize(key).unwrap();
        }
        cache.touch("a");
        let dir = cache.prepare("c", None).unwrap();
        std::fs::write(dir.join("media.m3u8"), vec![0u8; 300]).unwrap();
        cache.finalize("c").unwrap();
        assert!(cache.dir("a").exists());
        assert!(!cache.dir("b").exists());
        assert!(cache.dir("c").exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
