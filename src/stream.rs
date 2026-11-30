//! Local media streaming — a tokenized HTTP server on 127.0.0.1 serving
//! plaintext byte ranges over a resolved logical file, like TDrive's media
//! service. Plain files map 1:1 onto stored bytes; encrypted files go
//! through TDE1 range decryption. URLs carry a random token — the
//! capability — and sessions stay open so players can issue many range
//! requests.
//!
//! Ranges are transported through a bounded 1 MiB block cache with
//! sequential readahead. Containers browsers cannot play directly can be
//! remuxed copy-only to fMP4 HLS under `/hls/<token>/` when ffmpeg is
//! available. That path never re-encodes; unsupported audio codecs (MP3,
//! DTS, TrueHD, Opus, Vorbis) and embedded subtitles are dropped by the
//! explicit stream mapping rather than transcoded.

mod cache;
mod transmux;

use crate::http::{self, Range};
use crate::remote::Remote;
use anyhow::{Context, Result, bail};
use cache::{
    AccessState, ByteLru, CacheKey, DEFAULT_CACHE_BYTES, READAHEAD_BLOCKS, TRANSPORT_BLOCK,
    block_count, plan_fetch_spans, split_span_blocks,
};
use grammers_client::session::types::PeerRef;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use transmux::{
    FfmpegTool, HLS_CACHE_BYTES, HlsCache, SystemRunner, TransmuxPlan, direct_container,
    generate_master_playlist, plan_from_probe, probe_input, run_transmux, transmux_container,
};

static SERVER: OnceLock<Server> = OnceLock::new();

struct Server {
    port: u16,
    state: ConnState,
    remote: Remote,
}

#[derive(Clone)]
struct ConnState {
    port: u16,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    byte_cache: Arc<Mutex<ByteLru>>,
    hls: Arc<HlsManager>,
}

/// Everything needed to serve one logical file.
#[derive(Clone)]
pub struct Session {
    /// Body parts in order: (msg_id, stored size).
    pub parts: Vec<(i64, i64)>,
    /// Logical plaintext size (== stored size when unencrypted).
    pub plaintext_size: i64,
    pub name: String,
    /// The stored stream is TDE1 ciphertext.
    pub encrypted: bool,
    /// Arbitrary source-chat media as (peer, message id). Unlike drive parts,
    /// this is one self-contained Telegram media object.
    pub source: Option<(PeerRef, i64)>,
    /// MIME type supplied by Telegram. Filename inference remains the fallback.
    pub mime_type: String,
    /// Drive/channel id — or the source peer id for source media — part of
    /// cache and playback identity because Telegram message ids are only
    /// unique within a peer.
    pub drive_id: i64,
    /// Namespace object id (`f:…`), or a synthetic source-media identity,
    /// for playback memory and diagnostics.
    pub object_id: String,
    /// TDX1 upload time, used for Last-Modified.
    pub upload_time: i64,
    /// Best video preview/thumbnail rendition, when one exists.
    pub preview: Option<PreviewSource>,
    access: Arc<AccessState>,
}

/// A stored rendition body exposed as the video seek/preview frame.
#[derive(Clone)]
pub struct PreviewSource {
    pub parts: Vec<(i64, i64)>,
    pub stored_size: i64,
    pub encrypted: bool,
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        parts: Vec<(i64, i64)>,
        plaintext_size: i64,
        name: String,
        encrypted: bool,
        drive_id: i64,
        object_id: String,
        upload_time: i64,
        preview: Option<PreviewSource>,
    ) -> Self {
        Self {
            parts,
            plaintext_size,
            name,
            encrypted,
            source: None,
            mime_type: String::new(),
            drive_id,
            object_id,
            upload_time,
            preview,
            access: Arc::new(AccessState::default()),
        }
    }

    /// A source-media session reads one Telegram message rather than stored
    /// drive body parts. `source_id` is the stable bare peer id retained by the
    /// source store; the packed peer id is included in the object identity so
    /// users, groups, and channels cannot collide.
    pub fn new_source(
        plaintext_size: i64,
        name: String,
        mime_type: String,
        peer: PeerRef,
        msg_id: i64,
        source_id: i64,
        upload_time: i64,
    ) -> Self {
        let packed_peer = peer.id.bot_api_dialog_id().unwrap_or(0);
        Self {
            parts: Vec::new(),
            plaintext_size,
            name,
            encrypted: false,
            source: Some((peer, msg_id)),
            mime_type,
            drive_id: source_id,
            object_id: format!("source:{source_id}:{packed_peer}:{msg_id}"),
            upload_time,
            preview: None,
            access: Arc::new(AccessState::default()),
        }
    }

    fn total(&self) -> u64 {
        self.plaintext_size.max(0) as u64
    }

    /// Stable identity of the bytes/container for cache reuse. Copies that
    /// rebind the same Telegram bodies share transmux output; object ids do
    /// not participate because they are namespace identity, not content.
    fn content_key(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.drive_id.to_le_bytes());
        h.update(transmux::extension(&self.name).as_bytes());
        h.update(self.plaintext_size.to_le_bytes());
        h.update([self.encrypted as u8]);
        if let Some((peer, msg_id)) = self.source {
            h.update(peer.id.bot_api_dialog_id().unwrap_or(0).to_le_bytes());
            h.update(msg_id.to_le_bytes());
        }
        for (id, size) in &self.parts {
            h.update(id.to_le_bytes());
            h.update(size.to_le_bytes());
        }
        hex::encode(h.finalize())
    }

    /// Strong validator for this object representation. Unlike the shared
    /// transmux cache key, it includes the namespace object id so a replaced
    /// or copied object cannot be confused by cache validators.
    fn entity_key(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.object_id.as_bytes());
        h.update(self.content_key().as_bytes());
        hex::encode(h.finalize())
    }
}

struct HlsManager {
    tool: Option<FfmpegTool>,
    cache: Arc<HlsCache>,
    jobs: Arc<Mutex<HashMap<String, HlsJob>>>,
}

#[derive(Clone)]
enum HlsJob {
    Running,
    Ready,
    Failed(String, u64),
}

impl HlsManager {
    fn new() -> Result<Self> {
        let runner = SystemRunner;
        let tool = FfmpegTool::detect(&runner);
        let root = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("tdrive")
            .join("hls");
        Ok(Self {
            tool,
            cache: Arc::new(HlsCache::load(root, HLS_CACHE_BYTES)?),
            jobs: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Start a transmux unless one is already running/complete for this
    /// content identity. The input is this server's tokenized plaintext
    /// stream URL, so ffmpeg sees one seekable HTTP file and TDE1 remains
    /// transparent to the transmuxer.
    fn ensure(self: &Arc<Self>, session: &Session, input_url: String) -> Result<HlsJob> {
        let key = session.content_key();
        if self.cache.complete(&key) {
            self.cache.touch(&key);
            return Ok(HlsJob::Ready);
        }
        if let Some(job) = self.jobs.lock().unwrap().get(&key).cloned() {
            match job {
                HlsJob::Failed(e, at) => {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    if now.saturating_sub(at) < 30 {
                        bail!(e);
                    }
                    // A network-mounted input can fail transiently. Don't
                    // pin the content identity forever, but back retries
                    // off so an incompatible codec does not spin ffmpeg.
                    self.jobs.lock().unwrap().remove(&key);
                }
                job => return Ok(job),
            }
        }
        let tool = self
            .tool
            .clone()
            .context("ffmpeg not found on PATH or next to the executable")?;
        self.jobs
            .lock()
            .unwrap()
            .insert(key.clone(), HlsJob::Running);
        let manager = self.clone();
        tokio::spawn(async move {
            let cache_key = key.clone();
            let cache = manager.cache.clone();
            let result = tokio::task::spawn_blocking(move || {
                run_hls_job(&tool, &input_url, &cache, &cache_key)
            })
            .await
            .map_err(|e| anyhow::anyhow!("transmux task join: {e}"));
            let failed_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let outcome = match result {
                Ok(Ok(())) => HlsJob::Ready,
                Ok(Err(e)) => HlsJob::Failed(format!("{e:#}"), failed_at),
                Err(e) => HlsJob::Failed(format!("{e:#}"), failed_at),
            };
            manager.jobs.lock().unwrap().insert(key, outcome);
        });
        Ok(HlsJob::Running)
    }
}

fn run_hls_job(tool: &FfmpegTool, input_url: &str, cache: &HlsCache, key: &str) -> Result<()> {
    let runner = SystemRunner;
    let probe = probe_input(tool, &runner, input_url).ok().flatten();
    let plan = match &probe {
        Some(p) => plan_from_probe(p).context("no copy-compatible h264/hevc video stream found")?,
        None => TransmuxPlan::auto(),
    };
    let bit_rate = probe.as_ref().and_then(|p| p.bit_rate);
    let dir = cache.prepare(key, bit_rate)?;
    let result =
        run_transmux(tool, &runner, input_url, &dir, &plan).and_then(|_| cache.finalize(key));
    if result.is_err() {
        cache.abandon(key);
    }
    result
}

/// Bind the streaming listener once. The shared master-key cell means
/// locking the drive revokes encrypted streams the way TDrive's session
/// teardown does.
pub async fn ensure_server(remote: Remote) -> Result<()> {
    if SERVER.get().is_some() {
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let state = ConnState {
        port,
        sessions: Arc::new(Mutex::new(HashMap::new())),
        byte_cache: Arc::new(Mutex::new(ByteLru::new(DEFAULT_CACHE_BYTES))),
        hls: Arc::new(HlsManager::new()?),
    };
    let server = Server {
        port,
        state: state.clone(),
        remote: remote.clone(),
    };
    let _ = SERVER.set(server);
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(serve_conn(sock, state.clone(), remote.clone()));
        }
    });
    Ok(())
}

/// Revoke every source-media session for a peer. Drive-file sessions have no
/// source peer and are deliberately left untouched.
pub fn close_source_sessions(peer: PeerRef) {
    if let Some(server) = SERVER.get() {
        server
            .state
            .sessions
            .lock()
            .unwrap()
            .retain(|_, session| session.source.map(|(p, _)| p) != Some(peer));
    }
}

/// Register a session and return its stream URL. MP4-family files warm
/// their tail blocks asynchronously because many writers place `moov`
/// there; warming it makes browser playback start after far fewer seeks.
pub fn open(session: Session) -> Result<String> {
    let server = SERVER.get().context("stream server not started")?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let name = urlencoding::encode(&session.name).to_string();
    server
        .state
        .sessions
        .lock()
        .unwrap()
        .insert(token.clone(), session);
    warm_mp4_index(&server.state, &server.remote, &token);
    Ok(format!(
        "http://127.0.0.1:{}/stream/{token}/{name}",
        server.port
    ))
}

/// HLS master URL for a session token. Copy-compatible MP4/WebM-style
/// files intentionally do not need this endpoint and direct-stream even
/// when ffmpeg is absent.
pub fn hls_url(token: &str) -> Result<String> {
    let server = SERVER.get().context("stream server not started")?;
    Ok(format!(
        "http://127.0.0.1:{}/hls/{token}/master.m3u8",
        server.port
    ))
}

/// Preview-frame URL for a session token, present only when the session
/// carries a video rendition.
pub fn preview_url(token: &str) -> Result<String> {
    let server = SERVER.get().context("stream server not started")?;
    Ok(format!("http://127.0.0.1:{}/preview/{token}", server.port))
}

/// Extract the token from a stream URL returned by `open`.
pub fn token_from_url(url: &str) -> Option<&str> {
    url.split('/').nth(4)
}

/// Whether this file needs the ffmpeg copy-only HLS path for browser
/// playback. Browser-compatible containers always keep direct streaming.
pub fn needs_transmux(name: &str) -> bool {
    transmux_container(name) && !direct_container(name)
}

/// MIME mapping exposed for stream metadata events.
pub fn mime_type(name: &str) -> String {
    mime_for(name)
}

/// Whether this server found ffmpeg on PATH or beside the executable.
pub fn ffmpeg_available() -> bool {
    SERVER
        .get()
        .map(|s| s.state.hls.tool.is_some())
        .unwrap_or(false)
}

fn warm_mp4_index(state: &ConnState, remote: &Remote, token: &str) {
    let Some(session) = state.sessions.lock().unwrap().get(token).cloned() else {
        return;
    };
    if !matches!(
        transmux::extension(&session.name).as_str(),
        "mp4" | "m4v" | "mov"
    ) {
        return;
    }
    let total = session.total();
    if total == 0 {
        return;
    }
    let warm = (2 * TRANSPORT_BLOCK).min(total);
    let start = total - warm;
    let state = state.clone();
    let remote = remote.clone();
    let token = token.to_string();
    tokio::spawn(async move {
        // Warmup errors are intentionally ignored — playback still works
        // through ordinary demand fetches.
        let _ = cached_read_range(&remote, &state, &token, &session, start, total).await;
    });
}

async fn serve_conn(
    mut sock: tokio::net::TcpStream,
    state: ConnState,
    remote: Remote,
) -> Result<()> {
    let (req, _rest) = match http::read_head(&mut sock).await {
        Ok(r) => r,
        Err(_) => return http::reply(&mut sock, 400).await,
    };
    let head = req.method == "HEAD";
    if req.method != "GET" && req.method != "HEAD" {
        return http::respond(&mut sock, 405, &[("Allow", "GET, HEAD")], b"method").await;
    }
    let path = req.path.split(['?', '#']).next().unwrap_or("/");
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    match segments.next() {
        Some("stream") => {
            let token = segments.next().unwrap_or("");
            serve_stream(&mut sock, &req, &state, &remote, token, head).await
        }
        Some("preview") => {
            let token = segments.next().unwrap_or("");
            serve_preview(&mut sock, &state, &remote, token, head).await
        }
        Some("hls") => {
            let token = segments.next().unwrap_or("");
            let asset = segments.next().unwrap_or("master.m3u8");
            serve_hls(&mut sock, &state, token, asset, head).await
        }
        _ => http::respond(&mut sock, 404, &[], b"not found").await,
    }
}

fn session_for(state: &ConnState, token: &str) -> Option<Session> {
    state.sessions.lock().unwrap().get(token).cloned()
}

async fn serve_stream(
    sock: &mut tokio::net::TcpStream,
    req: &http::Request,
    state: &ConnState,
    remote: &Remote,
    token: &str,
    head: bool,
) -> Result<()> {
    let Some(session) = session_for(state, token) else {
        return http::respond(sock, 404, &[], b"gone").await;
    };
    if session.encrypted && remote.master_key().is_none() {
        return http::respond(sock, 403, &[], b"drive locked").await;
    }
    let total = session.total();
    let (start, end_excl, partial) = match http::range(req.header("range"), total) {
        Range::Span(s, e) => (s, e, true),
        Range::Unsatisfiable => {
            let headers = [("Content-Range", format!("bytes */{total}"))];
            return http::respond(
                sock,
                416,
                &headers
                    .iter()
                    .map(|(k, v)| (*k, v.as_str()))
                    .collect::<Vec<_>>(),
                b"range",
            )
            .await;
        }
        Range::Full => (0, total, false),
    };
    if total == 0 && partial {
        let headers = [("Content-Range", "bytes */0".to_string())];
        return http::respond(
            sock,
            416,
            &headers
                .iter()
                .map(|(k, v)| (*k, v.as_str()))
                .collect::<Vec<_>>(),
            b"range",
        )
        .await;
    }

    let len = end_excl.saturating_sub(start);
    let bytes = if head || len == 0 {
        Vec::new()
    } else {
        match cached_read_range(remote, state, token, &session, start, end_excl).await {
            Ok(b) => b,
            Err(_) => return http::respond(sock, 500, &[], b"read failed").await,
        }
    };
    let entity_len = if head { len } else { bytes.len() as u64 };
    let mut headers = base_entity_headers(&session);
    if partial {
        headers.push((
            "Content-Range".into(),
            format!("bytes {start}-{}/{total}", end_excl.saturating_sub(1)),
        ));
    }
    http::respond_len(
        sock,
        if partial { 206 } else { 200 },
        &headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect::<Vec<_>>(),
        &bytes,
        entity_len,
    )
    .await
}

/// Read plaintext through the session's 1 MiB block cache. Missing adjacent
/// blocks are coalesced into one upstream `read_range`; sequential readers
/// fetch one additional block ahead.
async fn cached_read_range(
    remote: &Remote,
    state: &ConnState,
    token: &str,
    session: &Session,
    start: u64,
    end: u64,
) -> Result<Vec<u8>> {
    let total = session.total();
    let end = end.min(total);
    if start >= end {
        return Ok(Vec::new());
    }
    let cache_capacity = state.byte_cache.lock().unwrap().capacity_bytes() as u64;
    if end - start > cache_capacity / 2 {
        // Very large/full-file reads would evict their own leading blocks
        // before assembly. Bypass the cache; normal player range requests
        // still take the cached path.
        return read_plaintext_range(remote, session, start, end).await;
    }
    let blocks = block_count(total);
    let mut present = vec![false; blocks as usize];
    {
        let cache = state.byte_cache.lock().unwrap();
        for (i, p) in present.iter_mut().enumerate() {
            let key = CacheKey {
                session: token.into(),
                block: i as u64,
            };
            *p = cache.peek(&key).is_some();
        }
    }
    let sequential = session.access.is_sequential(start);
    let spans = plan_fetch_spans(start, end, total, &present, sequential, READAHEAD_BLOCKS);
    for (span_start, span_end) in spans {
        let fetched = read_plaintext_range(remote, session, span_start, span_end).await?;
        for (block, bytes) in split_span_blocks(span_start, &fetched, total) {
            state.byte_cache.lock().unwrap().insert(
                CacheKey {
                    session: token.into(),
                    block,
                },
                bytes,
            );
        }
    }

    let first = start / TRANSPORT_BLOCK;
    let last = (end - 1) / TRANSPORT_BLOCK;
    let mut out = Vec::with_capacity((end - start) as usize);
    for block in first..=last {
        let key = CacheKey {
            session: token.into(),
            block,
        };
        let bytes = state
            .byte_cache
            .lock()
            .unwrap()
            .get(&key)
            .context("cache block missing after fetch")?;
        let (bs, be) = cache::block_span(block, total);
        let from = start.max(bs).saturating_sub(bs) as usize;
        let to = end.min(be).saturating_sub(bs) as usize;
        if from >= bytes.len() && to > from {
            bail!("short cache block");
        }
        out.extend_from_slice(&bytes[from..to.min(bytes.len())]);
    }
    session.access.finish(end);
    Ok(out)
}

async fn read_plaintext_range(
    remote: &Remote,
    session: &Session,
    start: u64,
    end: u64,
) -> Result<Vec<u8>> {
    if let Some((peer, msg_id)) = session.source {
        remote.read_media_range(peer, msg_id, start, end).await
    } else {
        remote
            .read_range(&session.parts, start, end, session.encrypted)
            .await
    }
}

fn base_entity_headers(session: &Session) -> Vec<(String, String)> {
    let content_type = if session.mime_type.is_empty() {
        mime_for(&session.name)
    } else {
        session.mime_type.clone()
    };
    let mut headers = vec![
        ("Content-Type".into(), content_type),
        ("Accept-Ranges".into(), "bytes".into()),
        ("Cache-Control".into(), "no-store".into()),
        ("ETag".into(), format!("\"{}\"", session.entity_key())),
    ];
    if session.upload_time > 0 {
        headers.push(("Last-Modified".into(), http_date(session.upload_time)));
    }
    headers
}

async fn serve_preview(
    sock: &mut tokio::net::TcpStream,
    state: &ConnState,
    remote: &Remote,
    token: &str,
    head: bool,
) -> Result<()> {
    let Some(session) = session_for(state, token) else {
        return http::respond(sock, 404, &[], b"gone").await;
    };
    let Some(ref preview) = session.preview else {
        return http::respond(sock, 404, &[], b"no preview").await;
    };
    if preview.encrypted && remote.master_key().is_none() {
        return http::respond(sock, 403, &[], b"drive locked").await;
    }
    // Encrypted plaintext is slightly smaller than ciphertext due TDE1
    // headers/tags. The upper bound is safe: RangeDecryptor validates the
    // real stream length and returns the shorter plaintext actually present.
    let upper = preview.stored_size.max(0) as u64;
    let bytes = if head {
        Vec::new()
    } else {
        match remote
            .read_range(&preview.parts, 0, upper, preview.encrypted)
            .await
        {
            Ok(b) => strip_tdr1(b),
            Err(_) => return http::respond(sock, 500, &[], b"read failed").await,
        }
    };
    // HEAD still needs the entity length; previews are small, so fetch them.
    let (bytes, entity_len) = if head {
        match remote
            .read_range(&preview.parts, 0, upper, preview.encrypted)
            .await
        {
            Ok(b) => {
                let b = strip_tdr1(b);
                let len = b.len() as u64;
                (Vec::new(), len)
            }
            Err(_) => return http::respond(sock, 500, &[], b"read failed").await,
        }
    } else {
        let len = bytes.len() as u64;
        (bytes, len)
    };
    let headers = [
        ("Content-Type", "image/jpeg".to_string()),
        ("Cache-Control", "no-store".to_string()),
        ("ETag", format!("\"{}-preview\"", session.entity_key())),
    ];
    http::respond_len(
        sock,
        200,
        &headers
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect::<Vec<_>>(),
        &bytes,
        entity_len,
    )
    .await
}

fn strip_tdr1(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.len() > 8 && &bytes[..4] == b"TDR1" {
        let n = u32::from_be_bytes(bytes[4..8].try_into().unwrap()) as usize;
        if 8 + n <= bytes.len() {
            return bytes.split_off(8 + n);
        }
    }
    bytes
}

async fn serve_hls(
    sock: &mut tokio::net::TcpStream,
    state: &ConnState,
    token: &str,
    asset: &str,
    head: bool,
) -> Result<()> {
    let Some(session) = session_for(state, token) else {
        return http::respond(sock, 404, &[], b"gone").await;
    };
    if direct_container(&session.name) {
        return http::respond(
            sock,
            415,
            &[],
            b"copy-compatible container: use the direct stream endpoint",
        )
        .await;
    }
    if !transmux_container(&session.name) {
        return http::respond(sock, 415, &[], b"container is not transmuxable").await;
    }
    if asset.contains('/') || asset.contains('\\') || asset.contains("..") {
        return http::respond(sock, 400, &[], b"bad asset").await;
    }
    let valid = asset == "master.m3u8"
        || asset == "media.m3u8"
        || asset == "init.mp4"
        || (asset.starts_with("seg_") && asset.ends_with(".m4s"));
    if !valid {
        return http::respond(sock, 404, &[], b"unknown asset").await;
    }

    let encoded = urlencoding::encode(&session.name).to_string();
    let input = format!("http://127.0.0.1:{}/stream/{token}/{encoded}", state.port);
    let key = session.content_key();
    let job = match state.hls.ensure(&session, input) {
        Ok(job) => job,
        Err(e) => {
            return http::respond(sock, 503, &[], e.to_string().as_bytes()).await;
        }
    };
    if let HlsJob::Failed(e, _) = job {
        return http::respond(sock, 502, &[], e.as_bytes()).await;
    }

    let path = state.hls.cache.dir(&key).join(asset);
    if asset == "master.m3u8" && !path.exists() {
        // The exact bit-rate variant is written as soon as probing finishes;
        // this equivalent fallback lets a player start immediately.
        return respond_bytes(
            sock,
            head,
            200,
            generate_master_playlist(None).into_bytes(),
            "application/vnd.apple.mpegurl",
            "no-store",
        )
        .await;
    }
    if !path.exists() {
        return match job {
            HlsJob::Running => {
                http::respond(sock, 503, &[("Retry-After", "1")], b"transmuxing").await
            }
            HlsJob::Ready => http::respond(sock, 404, &[], b"asset missing").await,
            HlsJob::Failed(e, _) => http::respond(sock, 502, &[], e.as_bytes()).await,
        };
    }
    let mime = match asset {
        "master.m3u8" | "media.m3u8" => "application/vnd.apple.mpegurl",
        "init.mp4" => "video/mp4",
        _ => "video/iso.segment",
    };
    let cache_control = if asset.ends_with(".m3u8") {
        "no-store"
    } else {
        "public, max-age=31536000, immutable"
    };
    serve_file_response(sock, &path, mime, cache_control, head).await
}

async fn serve_file_response(
    sock: &mut tokio::net::TcpStream,
    path: &std::path::Path,
    mime: &str,
    cache_control: &str,
    head: bool,
) -> Result<()> {
    let len = match tokio::fs::metadata(path).await {
        Ok(m) => m.len(),
        Err(_) => return http::respond(sock, 404, &[], b"missing").await,
    };
    let bytes = if head {
        Vec::new()
    } else {
        match tokio::fs::read(path).await {
            Ok(b) => b,
            Err(_) => return http::respond(sock, 500, &[], b"read failed").await,
        }
    };
    let headers = [
        ("Content-Type", mime.to_string()),
        ("Cache-Control", cache_control.to_string()),
    ];
    http::respond_len(
        sock,
        200,
        &headers
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect::<Vec<_>>(),
        &bytes,
        len,
    )
    .await
}

async fn respond_bytes(
    sock: &mut tokio::net::TcpStream,
    head: bool,
    code: u16,
    bytes: Vec<u8>,
    mime: &str,
    cache_control: &str,
) -> Result<()> {
    let len = bytes.len() as u64;
    let headers = [
        ("Content-Type", mime.to_string()),
        ("Cache-Control", cache_control.to_string()),
    ];
    http::respond_len(
        sock,
        code,
        &headers
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect::<Vec<_>>(),
        if head { &[] } else { &bytes },
        len,
    )
    .await
}

/// Extension-aware media MIME mapping. Explicit families cover types
/// `mime_guess` either misses or maps inconsistently across platforms;
/// the crate remains the fallback for less common extensions.
fn mime_for(name: &str) -> String {
    let ext = transmux::extension(name);
    let mime = match ext.as_str() {
        // Video families.
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" | "mk3d" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "ts" | "m2ts" => "video/mp2t",
        "flv" => "video/x-flv",
        "wmv" => "video/x-ms-wmv",
        "ogv" => "video/ogg",
        "mpeg" | "mpg" => "video/mpeg",
        // Audio families.
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        // Images.
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        // Documents and text/code.
        "pdf" => "application/pdf",
        "txt" | "md" | "log" | "rs" | "py" | "js" | "tsx" | "jsx" | "c" | "cc" | "cpp" | "h"
        | "hpp" | "cs" | "java" | "kt" | "go" | "rb" | "php" | "swift" | "sh" | "ps1" | "sql"
        | "toml" | "ini" | "cfg" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "xml" => "application/xml",
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "yaml" | "yml" => "application/yaml",
        _ => {
            return mime_guess::from_path(name)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
        }
    };
    mime.to_string()
}

/// RFC 9110 IMF-fixdate without pulling in a date/time crate.
fn http_date(unix: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let weekday = (days + 4).rem_euclid(7) as usize; // 1970-01-01 was Thursday.
    let (year, month, day) = civil_from_days(days);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[weekday],
        day,
        MONTHS[(month - 1) as usize],
        year,
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// Howard Hinnant's civil-from-days conversion, days since 1970-01-01.
fn civil_from_days(z0: i64) -> (i64, i64, i64) {
    let z = z0 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_mapping_covers_media_families() {
        let cases = [
            ("a.mp4", "video/mp4"),
            ("a.m4v", "video/mp4"),
            ("a.mov", "video/quicktime"),
            ("a.webm", "video/webm"),
            ("a.mkv", "video/x-matroska"),
            ("a.avi", "video/x-msvideo"),
            ("a.ts", "video/mp2t"),
            ("a.m2ts", "video/mp2t"),
            ("a.flv", "video/x-flv"),
            ("a.wmv", "video/x-ms-wmv"),
            ("a.ogv", "video/ogg"),
            ("a.mpeg", "video/mpeg"),
            ("a.mp3", "audio/mpeg"),
            ("a.m4a", "audio/mp4"),
            ("a.aac", "audio/aac"),
            ("a.wav", "audio/wav"),
            ("a.flac", "audio/flac"),
            ("a.ogg", "audio/ogg"),
            ("a.opus", "audio/opus"),
            ("a.bmp", "image/bmp"),
            ("a.svg", "image/svg+xml"),
            ("a.pdf", "application/pdf"),
            ("a.rs", "text/plain; charset=utf-8"),
            ("a.json", "application/json"),
        ];
        for (name, want) in cases {
            assert_eq!(mime_for(name), want, "{name}");
        }
    }

    #[test]
    fn mime_mapping_uses_mime_guess_fallback() {
        assert_eq!(mime_for("archive.zip"), "application/zip");
        assert_eq!(mime_for("no-extension"), "application/octet-stream");
    }

    #[test]
    fn http_dates_are_rfc9110_imf_fixdate() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_704_067_200), "Mon, 01 Jan 2024 00:00:00 GMT");
    }

    #[test]
    fn strip_tdr1_removes_envelope() {
        let mut bytes = b"TDR1".to_vec();
        bytes.extend_from_slice(&3u32.to_be_bytes());
        bytes.extend_from_slice(b"abc");
        bytes.extend_from_slice(b"jpeg");
        assert_eq!(strip_tdr1(bytes), b"jpeg");
    }

    #[test]
    fn direct_and_transmux_container_classification() {
        assert!(direct_container("movie.mp4"));
        assert!(!direct_container("movie.mkv"));
        assert!(transmux_container("movie.mkv"));
        assert!(transmux_container("movie.m2ts"));
        assert!(!transmux_container("movie.mp4"));
    }
}
