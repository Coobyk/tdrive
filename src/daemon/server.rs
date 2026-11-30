//! Daemon lifecycle, connection handling and command dispatch.

use super::paths;
use super::protocol::{self, Frame, PROTOCOL_VERSION, Request};
use super::socket;
use crate::config;
use crate::project::Namespace;
use crate::tg::{self, ChannelInfo, Command, Event, TransferState, UserInfo};
use anyhow::{Context, Result, anyhow, bail};
use interprocess::local_socket::traits::Listener as _;
use serde_json::{Value, json};
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct DErr {
    code: &'static str,
    message: String,
    hint: Option<String>,
}
impl DErr {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
        }
    }
    fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}
type DResult<T> = std::result::Result<T, DErr>;

#[derive(Default)]
struct State {
    ns: Option<Arc<Namespace>>,
    channels: Vec<ChannelInfo>,
    active: Option<ChannelInfo>,
    cwd: String,
    authorized: bool,
    user: Option<String>,
    vault: Option<(bool, bool, String)>,
    mount: Option<PathBuf>,
}

struct Shared {
    tx: tokio::sync::mpsc::UnboundedSender<Command>,
    state: Mutex<State>,
    events: tokio::sync::broadcast::Sender<Event>,
    action: Mutex<()>,
    shutdown: AtomicBool,
    endpoint: String,
}

fn event_pump(worker_rx: async_channel::Receiver<Event>, shared: Arc<Shared>) {
    std::thread::spawn(move || {
        while let Ok(ev) = worker_rx.recv_blocking() {
            {
                let mut st = shared.state.lock().unwrap();
                match &ev {
                    Event::Connected { authorized } => st.authorized = *authorized,
                    Event::SignedIn { name } => {
                        st.authorized = true;
                        st.user = Some(name.clone());
                    }
                    Event::SignedOut => {
                        st.authorized = false;
                        st.user = None;
                        st.active = None;
                        st.channels.clear();
                        st.ns = None;
                        st.cwd.clear();
                    }
                    Event::Channels(list) => st.channels = list.clone(),
                    Event::ChannelOpened { info, .. } => st.active = Some(info.clone()),
                    Event::Namespace(ns) => {
                        if !st.cwd.is_empty() && !ns.folders.contains_key(&st.cwd) {
                            st.cwd.clear();
                        }
                        st.ns = Some(ns.clone());
                    }
                    Event::VaultState {
                        configured,
                        unlocked,
                        hint,
                    } => st.vault = Some((*configured, *unlocked, hint.clone())),
                    Event::MountState { dir, error } => {
                        if error.is_none() {
                            st.mount = dir.clone();
                        }
                    }
                    _ => {}
                }
            }
            let _ = shared.events.send(ev);
        }
    });
}

/// Run the daemon in this process. This is the long-lived owner of the
/// instance lock; short CLI processes must never take it.
pub fn run() -> Result<()> {
    let _lock = config::instance_lock()
        .context("another tdrive GUI or daemon already owns this Telegram session")?;
    let handle = tg::spawn();
    let (events, _) = tokio::sync::broadcast::channel(512);
    let shared = Arc::new(Shared {
        tx: handle.tx.clone(),
        state: Mutex::new(State::default()),
        events,
        action: Mutex::new(()),
        shutdown: AtomicBool::new(false),
        endpoint: socket::endpoint_display().unwrap_or_default(),
    });
    event_pump(handle.rx, shared.clone());
    let (listener, endpoint) = socket::listener()?;
    listener.set_nonblocking(interprocess::local_socket::ListenerNonblockingMode::Accept)?;
    if let Ok(path) = config::daemon_pid_path() {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    eprintln!("tdrive daemon listening on {endpoint}");
    while !shared.shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok(stream) => {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    let _ = serve_conn(stream, shared);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e).context("accept daemon client"),
        }
    }
    socket::cleanup_endpoint();
    if let Ok(path) = config::daemon_pid_path() {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

fn serve_conn(stream: interprocess::local_socket::Stream, shared: Arc<Shared>) -> Result<()> {
    use interprocess::TryClone as _;
    let read = stream.try_clone()?;
    let mut reader = BufReader::new(read);
    let mut writer = stream;
    while let Some(req) = protocol::read_json_line::<_, Request>(&mut reader)? {
        let frame = if req.version != PROTOCOL_VERSION {
            Frame::error(
                &req.id,
                "bad_protocol",
                format!(
                    "protocol version mismatch: client {}, daemon {}",
                    req.version, PROTOCOL_VERSION
                ),
                Some("upgrade tdrive so CLI and daemon match".into()),
            )
        } else {
            dispatch(&shared, &req, &mut writer)
        };
        protocol::write_json_line(&mut writer, &frame)?;
        if req.command == "daemon.shutdown" && frame.ok {
            shared.shutdown.store(true, Ordering::SeqCst);
            std::thread::spawn(|| {
                let _ = socket::connect();
            });
            break;
        }
    }
    Ok(())
}

fn str_arg(v: &Value, key: &str) -> DResult<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| DErr::new("invalid_argument", format!("missing or invalid '{key}'")))
}
fn bool_arg(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}
fn timeout(v: &Value) -> Duration {
    Duration::from_secs(
        v.get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(180)
            .clamp(1, 3600),
    )
}
fn send(shared: &Shared, cmd: Command) -> DResult<()> {
    shared
        .tx
        .send(cmd)
        .map_err(|_| DErr::new("unavailable", "Telegram worker is gone"))
}

/// Serialize event-correlated backend operations. The Rust worker has one
/// global event stream rather than per-request envelopes, so overlapping
/// command completion would otherwise be ambiguous.
fn exchange(
    shared: &Shared,
    cmd: Command,
    wait: Duration,
    done: impl Fn(&Event) -> bool,
    mut observe: impl FnMut(&Event),
) -> DResult<Event> {
    let _guard = shared.action.lock().unwrap();
    let mut rx = shared.events.subscribe();
    send(shared, cmd)?;
    let deadline = Instant::now() + wait;
    loop {
        if Instant::now() > deadline {
            return Err(
                DErr::new("timeout", "timed out waiting for the Telegram worker")
                    .hint("check network connectivity or retry with --timeout"),
            );
        }
        match rx.try_recv() {
            Ok(ev) => {
                observe(&ev);
                if let Event::Error { context, message } = &ev {
                    return Err(DErr::new(
                        "operation_failed",
                        format!("{context}: {message}"),
                    ));
                }
                if let Event::MountState {
                    error: Some(message),
                    ..
                } = &ev
                {
                    return Err(DErr::new("operation_failed", format!("mount: {message}")));
                }
                if done(&ev) {
                    return Ok(ev);
                }
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                return Err(DErr::new("unavailable", "event stream closed"));
            }
        }
    }
}

fn direct<T>(rx: mpsc::Receiver<Result<T, String>>, wait: Duration) -> DResult<T> {
    match rx.recv_timeout(wait) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(DErr::new("operation_failed", e)),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(DErr::new("timeout", "timed out waiting for Telegram"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(DErr::new("unavailable", "worker disconnected"))
        }
    }
}

fn require_auth(shared: &Shared) -> DResult<()> {
    if shared.state.lock().unwrap().authorized {
        Ok(())
    } else {
        Err(DErr::new("authentication_required", "not signed in")
            .hint("run tdrive login in the foreground"))
    }
}

fn list_channels(shared: &Shared, wait: Duration) -> DResult<Vec<ChannelInfo>> {
    require_auth(shared)?;
    let ev = exchange(
        shared,
        Command::ListChannels,
        wait,
        |e| matches!(e, Event::Channels(_)),
        |_| {},
    )?;
    if let Event::Channels(list) = ev {
        Ok(list)
    } else {
        Err(DErr::new("operation_failed", "unexpected worker reply"))
    }
}

fn ensure_drive(shared: &Shared, sel: Option<String>, wait: Duration) -> DResult<ChannelInfo> {
    require_auth(shared)?;
    {
        let st = shared.state.lock().unwrap();
        if let Some(active) = &st.active {
            let matches = sel
                .as_deref()
                .is_none_or(|s| active.id.to_string() == s || active.title.eq_ignore_ascii_case(s));
            if matches && st.ns.is_some() {
                return Ok(active.clone());
            }
        }
    }
    let channels = list_channels(shared, wait)?;
    let cfg = config::AppConfig::load().ok().flatten();
    let chosen = if let Some(sel) = sel {
        channels
            .iter()
            .find(|c| c.id.to_string() == sel || c.title.eq_ignore_ascii_case(&sel))
            .cloned()
            .ok_or_else(|| DErr::new("not_found", format!("no drive matches '{sel}'")))?
    } else if let Some(last) = cfg.and_then(|c| c.last_channel_id) {
        channels
            .iter()
            .find(|c| c.id == last)
            .cloned()
            .or_else(|| channels.first().cloned())
            .ok_or_else(|| DErr::new("not_found", "no drives on this account"))?
    } else {
        match channels.as_slice() {
            [one] => one.clone(),
            [] => return Err(DErr::new("not_found", "no drives on this account")),
            many => {
                return Err(DErr::new(
                    "invalid_request",
                    format!(
                        "multiple drives — use --drive-id or drive use ({} available)",
                        many.len()
                    ),
                ));
            }
        }
    };
    exchange(
        shared,
        Command::OpenChannel {
            id: chosen.id,
            access_hash: chosen.access_hash,
            title: chosen.title.clone(),
            kind: chosen.kind,
        },
        wait,
        |e| matches!(e, Event::SyncState { active: false }),
        |_| {},
    )?;
    Ok(chosen)
}

fn ns(shared: &Shared) -> DResult<Arc<Namespace>> {
    shared
        .state
        .lock()
        .unwrap()
        .ns
        .clone()
        .ok_or_else(|| DErr::new("unavailable", "drive namespace is not loaded yet"))
}
fn mutation(shared: &Shared, cmd: Command, wait: Duration) -> DResult<()> {
    exchange(
        shared,
        cmd,
        wait,
        |e| matches!(e, Event::Namespace(_)),
        |_| {},
    )?;
    Ok(())
}
fn channel_json(c: &ChannelInfo, active: Option<i64>) -> Value {
    json!({"id":c.id,"title":c.title,"kind":c.kind.as_str(),"active":active==Some(c.id)})
}
fn list_entries(ns: &Namespace, parent: &str) -> Vec<Value> {
    let mut rows: Vec<Value> = ns.folders.values().filter(|f| f.parent == parent && !f.tombstoned)
        .map(|f| json!({"id":f.id,"name":f.name,"kind":"folder","size":0,"encrypted":false}))
        .chain(ns.files.values().filter(|f| f.parent == parent && !f.tombstoned).map(|f| json!({"id":f.id,"name":f.name,"kind":"file","size":f.logical_size(),"encrypted":f.encrypted}))).collect();
    rows.sort_by_key(|v| {
        (
            v["kind"] != "folder",
            v["name"].as_str().unwrap_or("").to_lowercase(),
        )
    });
    rows
}
fn find_entries(ns: &Namespace, needle: &str) -> Vec<Value> {
    let n = needle.to_lowercase();
    let mut rows = Vec::new();
    for f in ns
        .folders
        .values()
        .filter(|f| !f.tombstoned && f.name.to_lowercase().contains(&n))
    {
        rows.push(
            json!({"id":f.id,"name":f.name,"kind":"folder","path":paths::folder_path(ns,&f.id)}),
        );
    }
    for f in ns
        .files
        .values()
        .filter(|f| !f.tombstoned && f.name.to_lowercase().contains(&n))
    {
        let dir = paths::folder_path(ns, &f.parent);
        rows.push(json!({"id":f.id,"name":f.name,"kind":"file","size":f.logical_size(),"path":format!("{}/{}",dir.trim_end_matches('/'),f.name)}));
    }
    rows.sort_by_key(|v| v["path"].as_str().unwrap_or("").to_lowercase());
    rows
}

fn transfer_wait(
    shared: &Shared,
    cmd: Command,
    wait: Duration,
    writer: &mut interprocess::local_socket::Stream,
    reqid: &str,
) -> DResult<()> {
    use std::collections::HashSet;
    let _guard = shared.action.lock().unwrap();
    let mut rx = shared.events.subscribe();
    send(shared, cmd)?;
    let deadline = Instant::now() + wait;
    let mut live = HashSet::new();
    let mut failed = 0usize;
    loop {
        if Instant::now() > deadline {
            return Err(DErr::new(
                "timeout",
                "timed out waiting for transfer completion",
            ));
        }
        match rx.try_recv() {
            Ok(ev) => {
                if let Event::Transfer(t) = &ev {
                    match t.state {
                        TransferState::Done => {
                            live.remove(&t.id);
                        }
                        TransferState::Failed => {
                            live.remove(&t.id);
                            failed += 1;
                        }
                        _ => {
                            live.insert(t.id.clone());
                        }
                    }
                    let _ = protocol::write_json_line(
                        &mut *writer,
                        &Frame::event(
                            reqid,
                            "transfer",
                            json!({"id":t.id,"label":t.label,"sent":t.sent,"total":t.total,"state":format!("{:?}",t.state).to_lowercase()}),
                        ),
                    );
                    if live.is_empty() {
                        if failed == 0 {
                            return Ok(());
                        }
                        return Err(DErr::new(
                            "operation_failed",
                            format!("{failed} transfer(s) failed"),
                        ));
                    }
                } else if let Event::Status { message } = &ev {
                    let _ = protocol::write_json_line(
                        &mut *writer,
                        &Frame::event(reqid, "status", json!({"message":message})),
                    );
                } else if let Event::Error { context, message } = &ev {
                    return Err(DErr::new(
                        "operation_failed",
                        format!("{context}: {message}"),
                    ));
                }
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                return Err(DErr::new("unavailable", "event stream closed"));
            }
        }
    }
}

fn dispatch(
    shared: &Shared,
    req: &Request,
    writer: &mut interprocess::local_socket::Stream,
) -> Frame {
    match dispatch_inner(shared, req, writer) {
        Ok(payload) => Frame::response(&req.id, payload),
        Err(e) => Frame::error(&req.id, e.code, e.message, e.hint),
    }
}

fn drive_sel(p: &Value) -> Option<String> {
    p.get("drive_id")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn dispatch_inner(
    shared: &Shared,
    req: &Request,
    writer: &mut interprocess::local_socket::Stream,
) -> DResult<Value> {
    let p = &req.payload;
    let wait = timeout(p);
    match req.command.as_str() {
        "daemon.ping" => Ok(json!({"ok":true,"protocol":PROTOCOL_VERSION})),
        "daemon.status" => {
            let st = shared.state.lock().unwrap();
            Ok(json!({
                "pid":std::process::id(),"endpoint":shared.endpoint,"authorized":st.authorized,
                "active_drive":st.active.as_ref().map(|c|channel_json(c,Some(c.id))).unwrap_or(Value::Null),
                "cwd":st.ns.as_ref().map(|n|paths::folder_path(n,&st.cwd)).unwrap_or_else(||"/".into()),
                "mount":st.mount,
                "vault":st.vault.as_ref().map(|(c,u,h)|json!({"configured":c,"unlocked":u,"hint":h})),
            }))
        }
        "daemon.shutdown" => {
            let _ = exchange(
                shared,
                Command::Unmount,
                std::cmp::min(wait, Duration::from_secs(8)),
                |e| {
                    matches!(
                        e,
                        Event::MountState {
                            dir: None,
                            error: None
                        }
                    )
                },
                |_| {},
            );
            Ok(json!({"stopping":true}))
        }
        "auth.whoami" => {
            require_auth(shared)?;
            let (tx, rx) = mpsc::channel();
            send(shared, Command::Whoami { reply: tx })?;
            let u: UserInfo = direct(rx, wait)?;
            Ok(json!({"user_id":u.user_id,"display_name":u.display_name,"username":u.username}))
        }
        "auth.logout" => {
            exchange(
                shared,
                Command::SignOut,
                wait,
                |e| matches!(e, Event::SignedOut),
                |_| {},
            )?;
            Ok(json!({"signed_out":true}))
        }
        "drive.list" => {
            let list = list_channels(shared, wait)?;
            let active = shared.state.lock().unwrap().active.as_ref().map(|c| c.id);
            Ok(json!({"drives":list.iter().map(|c|channel_json(c,active)).collect::<Vec<_>>()}))
        }
        "drive.use" => {
            let c = ensure_drive(shared, Some(str_arg(p, "drive")?), wait)?;
            shared.state.lock().unwrap().cwd.clear();
            Ok(json!({"drive":channel_json(&c,Some(c.id)),"cwd":"/"}))
        }
        "drive.create" => {
            require_auth(shared)?;
            let title = str_arg(p, "title")?;
            let cmd = if bool_arg(p, "shared") {
                Command::CreateSharedChannel {
                    title,
                    require_approval: bool_arg(p, "require_approval"),
                }
            } else {
                Command::CreateChannel { title }
            };
            exchange(
                shared,
                cmd,
                wait,
                |e| matches!(e, Event::SyncState { active: false }),
                |_| {},
            )?;
            let active = shared.state.lock().unwrap().active.clone();
            Ok(json!({"drive":active.map(|c|channel_json(&c,Some(c.id))).unwrap_or(Value::Null)}))
        }
        "drive.join" => {
            require_auth(shared)?;
            let link = str_arg(p, "link")?;
            let ev = exchange(
                shared,
                Command::JoinInvite { link },
                wait,
                |e| {
                    matches!(
                        e,
                        Event::SyncState { active: false } | Event::JoinRequested { .. }
                    )
                },
                |_| {},
            )?;
            if matches!(ev, Event::JoinRequested { .. }) {
                Ok(json!({"pending":true}))
            } else {
                let active = shared.state.lock().unwrap().active.clone();
                Ok(
                    json!({"pending":false,"drive":active.map(|c|channel_json(&c,Some(c.id))).unwrap_or(Value::Null)}),
                )
            }
        }
        "drive.link" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let ev = exchange(
                shared,
                Command::ExportInvite {
                    require_approval: bool_arg(p, "require_approval"),
                },
                wait,
                |e| matches!(e, Event::InviteLink { .. }),
                |_| {},
            )?;
            let Event::InviteLink { link } = ev else {
                unreachable!()
            };
            Ok(json!({"invite_link":link}))
        }
        "drive.requests" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let (tx, rx) = mpsc::channel();
            send(shared, Command::ListJoinRequests { reply: tx })?;
            let rows = direct(rx, wait)?;
            Ok(
                json!({"requests":rows.iter().map(|r|json!({"user_id":r.user_id,"access_hash":r.access_hash,"display_name":r.display_name,"username":r.username,"requested_at":r.requested_at,"about":r.about})).collect::<Vec<_>>()}),
            )
        }
        "drive.approve" | "drive.deny" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let user_id = p
                .get("user_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| DErr::new("invalid_argument", "missing user_id"))?;
            let access_hash = p
                .get("access_hash")
                .and_then(Value::as_i64)
                .ok_or_else(|| DErr::new("invalid_argument", "missing access_hash"))?;
            let (tx, rx) = mpsc::channel();
            send(
                shared,
                Command::HideJoinRequest {
                    user_id,
                    access_hash,
                    approve: req.command == "drive.approve",
                    reply: tx,
                },
            )?;
            direct(rx, wait)?;
            Ok(json!({"ok":true}))
        }
        "drive.leave" => {
            let drive = str_arg(p, "drive")?;
            let list = list_channels(shared, wait)?;
            let c = list
                .iter()
                .find(|c| c.id.to_string() == drive || c.title.eq_ignore_ascii_case(&drive))
                .cloned()
                .ok_or_else(|| DErr::new("not_found", "drive not found"))?;
            if !bool_arg(p, "yes") {
                return Err(DErr::new(
                    "confirmation_required",
                    "leaving a drive requires confirmation",
                )
                .hint("pass --yes"));
            }
            let (tx, rx) = mpsc::channel();
            send(
                shared,
                Command::LeaveChannel {
                    id: c.id,
                    access_hash: c.access_hash,
                    reply: tx,
                },
            )?;
            direct(rx, wait)?;
            Ok(json!({"left":c.id}))
        }
        "fs.pwd" => {
            let st = shared.state.lock().unwrap();
            let path = st
                .ns
                .as_ref()
                .map(|n| paths::folder_path(n, &st.cwd))
                .unwrap_or_else(|| "/".into());
            Ok(json!({"cwd":path,"cwd_id":st.cwd}))
        }
        "fs.cd" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let path = str_arg(p, "path")?;
            let snapshot = ns(shared)?;
            let cwd = shared.state.lock().unwrap().cwd.clone();
            let id = paths::resolve_dir(&snapshot, &cwd, &path)
                .ok_or_else(|| DErr::new("not_found", format!("no such folder: {path}")))?;
            shared.state.lock().unwrap().cwd = id.clone();
            Ok(json!({"cwd":paths::folder_path(&snapshot,&id),"cwd_id":id}))
        }
        "fs.list" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let path = p.get("path").and_then(Value::as_str).unwrap_or("");
            let snapshot = ns(shared)?;
            let cwd = shared.state.lock().unwrap().cwd.clone();
            let parent = paths::resolve_dir(&snapshot, &cwd, path)
                .ok_or_else(|| DErr::new("not_found", format!("no such folder: {path}")))?;
            Ok(
                json!({"path":paths::folder_path(&snapshot,&parent),"entries":list_entries(&snapshot,&parent)}),
            )
        }
        "fs.find" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let needle = str_arg(p, "query")?;
            Ok(json!({"entries":find_entries(&ns(shared)?.clone(),&needle)}))
        }
        "fs.mkdir" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let name = str_arg(p, "name")?;
            let parent = match p.get("parent").and_then(Value::as_str) {
                None => shared.state.lock().unwrap().cwd.clone(),
                Some(x) => {
                    let snapshot = ns(shared)?;
                    let cwd = shared.state.lock().unwrap().cwd.clone();
                    paths::resolve_dir(&snapshot, &cwd, x)
                        .ok_or_else(|| DErr::new("not_found", format!("no such folder: {x}")))?
                }
            };
            mutation(shared, Command::Mkdir { parent, name }, wait)?;
            Ok(json!({"created":true}))
        }
        "fs.remove" | "fs.restore" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let target = str_arg(p, "path")?;
            let snapshot = ns(shared)?;
            let cwd = shared.state.lock().unwrap().cwd.clone();
            let obj = paths::resolve_obj(&snapshot, &cwd, &target)
                .ok_or_else(|| DErr::new("not_found", format!("no such object: {target}")))?;
            if req.command == "fs.restore" {
                mutation(shared, Command::Restore { obj }, wait)?;
                return Ok(json!({"restored":true}));
            }
            let hard = bool_arg(p, "hard");
            if hard && !bool_arg(p, "yes") {
                return Err(DErr::new(
                    "confirmation_required",
                    "hard delete requires confirmation",
                )
                .hint("pass --yes"));
            }
            mutation(
                shared,
                if hard {
                    Command::Purge { obj }
                } else {
                    Command::Delete { obj }
                },
                wait,
            )?;
            Ok(json!({"removed":true,"hard":hard}))
        }
        "fs.move" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let target = str_arg(p, "path")?;
            let dest = str_arg(p, "destination")?;
            let snapshot = ns(shared)?;
            let cwd = shared.state.lock().unwrap().cwd.clone();
            let obj = paths::resolve_obj(&snapshot, &cwd, &target)
                .ok_or_else(|| DErr::new("not_found", format!("no such object: {target}")))?;
            let parent = paths::resolve_dir(&snapshot, &cwd, &dest)
                .ok_or_else(|| DErr::new("not_found", format!("no such folder: {dest}")))?;
            mutation(shared, Command::Move { obj, parent }, wait)?;
            Ok(json!({"moved":true}))
        }
        "fs.sync" | "fs.rebuild" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            exchange(
                shared,
                Command::Sync,
                wait,
                |e| matches!(e, Event::SyncState { active: false }),
                |_| {},
            )?;
            Ok(json!({"synced":true}))
        }
        "vault.status" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let v = shared.state.lock().unwrap().vault.clone();
            let (configured, unlocked, hint) = v.unwrap_or((false, false, String::new()));
            Ok(json!({"configured":configured,"unlocked":unlocked,"hint":hint}))
        }
        "vault.unlock" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let password = str_arg(p, "password")?;
            exchange(
                shared,
                Command::Unlock { password },
                wait,
                |e| matches!(e, Event::VaultState { unlocked: true, .. }),
                |_| {},
            )?;
            Ok(json!({"unlocked":true}))
        }
        "vault.lock" => {
            exchange(
                shared,
                Command::Lock,
                wait,
                |e| {
                    matches!(
                        e,
                        Event::VaultState {
                            unlocked: false,
                            ..
                        }
                    )
                },
                |_| {},
            )?;
            Ok(json!({"unlocked":false}))
        }
        "transfer.put" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let items = p
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(|| DErr::new("invalid_argument", "missing paths"))?
                .iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .collect::<Vec<_>>();
            if items.is_empty() {
                return Err(DErr::new("invalid_argument", "missing paths"));
            }
            let snapshot = ns(shared)?;
            let cwd = shared.state.lock().unwrap().cwd.clone();
            let parent = match p.get("parent").and_then(Value::as_str) {
                None => cwd,
                Some(x) => paths::resolve_dir(&snapshot, &shared.state.lock().unwrap().cwd, x)
                    .ok_or_else(|| DErr::new("not_found", format!("no such folder: {x}")))?,
            };
            let wrap = p.get("wrap").and_then(Value::as_str).map(str::to_string);
            transfer_wait(
                shared,
                Command::UploadItems {
                    items,
                    parent,
                    wrap,
                },
                wait,
                writer,
                &req.id,
            )?;
            Ok(json!({"uploaded":true}))
        }
        "transfer.get" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let target = str_arg(p, "path")?;
            let snapshot = ns(shared)?;
            let cwd = shared.state.lock().unwrap().cwd.clone();
            let file_id = paths::resolve_file(&snapshot, &cwd, &target)
                .ok_or_else(|| DErr::new("not_found", format!("no such file: {target}")))?;
            let name = snapshot
                .files
                .get(&file_id)
                .map(|f| f.name.clone())
                .unwrap_or_else(|| file_id.clone());
            let dest = match p.get("dest").and_then(Value::as_str) {
                Some(o) => {
                    let q = PathBuf::from(o);
                    if q.is_dir() { q.join(&name) } else { q }
                }
                None => std::env::current_dir()
                    .map_err(|e| DErr::new("operation_failed", e.to_string()))?
                    .join(&name),
            };
            transfer_wait(
                shared,
                Command::Download {
                    file_id,
                    dest: dest.clone(),
                },
                wait,
                writer,
                &req.id,
            )?;
            Ok(json!({"downloaded":dest}))
        }
        "transfer.cat" => {
            use base64::Engine as _;
            ensure_drive(shared, drive_sel(p), wait)?;
            let target = str_arg(p, "path")?;
            let snapshot = ns(shared)?;
            let cwd = shared.state.lock().unwrap().cwd.clone();
            let file_id = paths::resolve_file(&snapshot, &cwd, &target)
                .ok_or_else(|| DErr::new("not_found", format!("no such file: {target}")))?;
            let (tx, rx) = mpsc::channel();
            send(
                shared,
                Command::Cat {
                    file_id,
                    chunks: tx,
                },
            )?;
            let deadline = Instant::now() + wait;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(DErr::new("timeout", "timed out reading file"));
                }
                match rx.recv_timeout(left.min(Duration::from_secs(5))) {
                    Ok(Ok(bytes)) => {
                        if bytes.is_empty() {
                            break;
                        }
                        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                        protocol::write_json_line(
                            &mut *writer,
                            &Frame::event(&req.id, "cat", json!({"data":data})),
                        )
                        .map_err(|e| DErr::new("unavailable", e.to_string()))?;
                    }
                    Ok(Err(e)) => return Err(DErr::new("operation_failed", e)),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            Ok(json!({"eof":true}))
        }
        "mount.start" => {
            ensure_drive(shared, drive_sel(p), wait)?;
            let dir = PathBuf::from(str_arg(p, "dir")?);
            exchange(
                shared,
                Command::Mount { dir },
                wait,
                |e| {
                    matches!(
                        e,
                        Event::MountState {
                            dir: Some(_),
                            error: None
                        }
                    )
                },
                |_| {},
            )?;
            Ok(json!({"mounted":true}))
        }
        "mount.status" => Ok(json!({"mount":shared.state.lock().unwrap().mount})),
        "mount.stop" => {
            exchange(
                shared,
                Command::Unmount,
                wait,
                |e| {
                    matches!(
                        e,
                        Event::MountState {
                            dir: None,
                            error: None
                        }
                    )
                },
                |_| {},
            )?;
            Ok(json!({"mounted":false}))
        }
        other => Err(DErr::new(
            "unsupported",
            format!("unsupported command '{other}'"),
        )),
    }
}

pub fn ping(wait: Duration) -> Result<Value> {
    use interprocess::TryClone as _;
    let stream = socket::connect()?;
    let read = stream.try_clone()?;
    let mut reader = BufReader::new(read);
    let mut writer = stream;
    let req = Request {
        id: "ping".into(),
        version: PROTOCOL_VERSION,
        command: "daemon.ping".into(),
        payload: json!({"timeout":wait.as_secs()}),
    };
    protocol::write_json_line(&mut writer, &req)?;
    let frame: Frame = protocol::read_json_line(&mut reader)?
        .ok_or_else(|| anyhow!("daemon closed connection"))?;
    if frame.ok {
        Ok(frame.payload)
    } else {
        Err(anyhow!(
            frame
                .error
                .map(|e| e.message)
                .unwrap_or_else(|| "ping failed".into())
        ))
    }
}

pub fn start_detached() -> Result<()> {
    if ping(Duration::from_secs(2)).is_ok() {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["daemon", "run"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    cmd.spawn().context("spawn detached tdrive daemon")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if ping(Duration::from_secs(1)).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    match config::instance_lock() {
        Ok(lock) => {
            drop(lock);
            bail!("daemon did not become ready")
        }
        Err(_) => bail!("another tdrive instance owns the session — close the GUI first"),
    }
}
