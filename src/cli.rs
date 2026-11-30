//! Command-line interface. Backend commands are thin daemon requests; the
//! long-lived daemon owns the Telegram session lock. Interactive login remains
//! foreground because Telegram sign-in must prompt on the controlling terminal.

use crate::config;
use crate::daemon::protocol::{self, Frame, PROTOCOL_VERSION, Request, exit_code};
use crate::daemon::{server, socket};
use crate::tg::{Command, Event};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{BufReader, Write as _};
use std::time::Duration;

const USAGE: &str = "tdrive — terminal interface

Daemon:
  tdrive daemon start|status|stop|restart
  tdrive version
  tdrive commands [--json]

Auth (interactive login/setup stay in the foreground because Telegram
credentials and 2FA must be entered on the controlling terminal):
  tdrive login | logout | whoami | status
  tdrive accounts [--switch ID] [--remove ID]

Drives:
  tdrive drives | drive list | drive use <id|title> | drive create <title> [--shared]
  tdrive drive join <invite> | drive link [--approval] | drive requests
  tdrive drive approve|deny <user-id> <access-hash> | drive leave <drive> [--yes]

Files:
  tdrive pwd | cd <path> | ls [path] | find <query>
  tdrive mkdir <name> [--in folder] | rm <path> [--hard] [--yes] | restore <path>
  tdrive mv <path> <destination> | put <paths>… [--to folder] [--wrap name]
  tdrive get <file> [--out path] | cat <file> | sync | rebuild
  (legacy aliases upload/download work unchanged)

Vault and mounts:
  tdrive vault status|unlock|lock
  tdrive mount start <dir-or-drive-letter> | mount status | mount stop

Global flags: --json --drive-id <id|title> --yes --timeout <secs> --non-interactive
Legacy drive selection flag: --drive <id|title>";

#[derive(Default)]
struct Opts {
    json: bool,
    drive: Option<String>,
    yes: bool,
    timeout: u64,
    non_interactive: bool,
    drive_legacy: Option<String>,
    check: bool,
    switch: Option<String>,
    remove: Option<String>,
    to: Option<String>,
    wrap: Option<String>,
    out: Option<String>,
    parent_in: Option<String>,
    hard: bool,
    shared: bool,
    approval: bool,
}

pub fn run(argv: Vec<String>) -> i32 {
    match inner(argv) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tdrive: {e:#}");
            1
        }
    }
}

fn inner(argv: Vec<String>) -> Result<()> {
    if argv.first().map(String::as_str) == Some("update") {
        return update_cli(argv.iter().any(|a| a == "--check"));
    }
    if argv.len() >= 2 && argv[0] == "daemon" && argv[1] == "run" {
        return server::run();
    }
    let (cmd, args, o) = parse(argv)?;
    if cmd == "help" || cmd == "--help" || cmd == "-h" {
        print!("{USAGE}");
        return Ok(());
    }
    match cmd.as_str() {
        "version" => print_out(
            o.json,
            json!({"version":crate::updater::CURRENT_VERSION,"protocol":PROTOCOL_VERSION}),
            || {
                println!(
                    "tdrive v{} (daemon protocol {PROTOCOL_VERSION})",
                    crate::updater::CURRENT_VERSION
                )
            },
        ),
        "commands" => print_out(true, manifest(), || {}),
        "login" => return login_foreground(),
        "accounts" => return accounts(o),
        "daemon" => return daemon_cmd(&args, o),
        _ => {}
    }
    server::start_detached()?;
    let timeout = if o.timeout == 0 { 180 } else { o.timeout };
    let drive = o.drive.clone().or(o.drive_legacy.clone());
    let mut payload = json!({"timeout":timeout,"yes":o.yes});
    if let Some(d) = drive {
        payload["drive_id"] = json!(d);
    }
    let (name, extra) = request_for(&cmd, &args, &o)?;
    merge(&mut payload, extra);
    let frame = request(&name, payload, cmd == "cat")?;
    if !frame.ok {
        let err = frame.error.clone().unwrap();
        if o.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"ok":false,"error":err}))?
            );
        } else {
            eprintln!("{}: {}", err.code, err.message);
            if let Some(h) = err.hint {
                eprintln!("hint: {h}");
            }
        }
        std::process::exit(exit_code(&err.code));
    }
    render(&cmd, &frame.payload, o.json);
    Ok(())
}

fn parse(argv: Vec<String>) -> Result<(String, Vec<String>, Opts)> {
    let mut it = argv.into_iter();
    let cmd = it.next().unwrap_or_else(|| "--help".into());
    let mut args = Vec::new();
    let mut o = Opts::default();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => o.json = true,
            "--yes" | "-y" => o.yes = true,
            "--non-interactive" => o.non_interactive = true,
            "--check" => o.check = true,
            "--hard" => o.hard = true,
            "--shared" => o.shared = true,
            "--approval" | "--require-approval" => o.approval = true,
            "--drive-id" => o.drive = Some(it.next().context("--drive-id needs a value")?),
            "--drive" => o.drive_legacy = Some(it.next().context("--drive needs a value")?),
            "--timeout" => o.timeout = it.next().context("--timeout needs a value")?.parse()?,
            "--switch" => o.switch = Some(it.next().context("--switch needs a value")?),
            "--remove" => o.remove = Some(it.next().context("--remove needs a value")?),
            "--to" => o.to = Some(it.next().context("--to needs a value")?),
            "--wrap" => o.wrap = Some(it.next().context("--wrap needs a value")?),
            "--out" => o.out = Some(it.next().context("--out needs a value")?),
            "--in" => o.parent_in = Some(it.next().context("--in needs a value")?),
            "--help" | "-h" => return Ok(("help".into(), vec![], o)),
            _ => args.push(a),
        }
    }
    Ok((cmd, args, o))
}

fn merge(a: &mut Value, b: Value) {
    if let (Some(x), Some(y)) = (a.as_object_mut(), b.as_object()) {
        for (k, v) in y {
            x.insert(k.clone(), v.clone());
        }
    }
}

fn request_for(cmd: &str, a: &[String], o: &Opts) -> Result<(String, Value)> {
    let need = |n: usize, what: &str| -> Result<()> {
        if a.len() < n {
            bail!("missing {what}")
        } else {
            Ok(())
        }
    };
    Ok(match cmd {
        "logout" => ("auth.logout".into(), json!({})),
        "whoami" => ("auth.whoami".into(), json!({})),
        "status" => ("daemon.status".into(), json!({})),
        "drives" => ("drive.list".into(), json!({})),
        "pwd" => ("fs.pwd".into(), json!({})),
        "cd" => {
            need(1, "path")?;
            ("fs.cd".into(), json!({"path":a[0]}))
        }
        "ls" => (
            "fs.list".into(),
            json!({"path":a.first().unwrap_or(&String::new())}),
        ),
        "find" => {
            need(1, "query")?;
            ("fs.find".into(), json!({"query":a[0]}))
        }
        "mkdir" => {
            need(1, "name")?;
            ("fs.mkdir".into(), json!({"name":a[0],"parent":o.parent_in}))
        }
        "rm" => {
            need(1, "path")?;
            ("fs.remove".into(), json!({"path":a[0],"hard":o.hard}))
        }
        "restore" => {
            need(1, "path")?;
            ("fs.restore".into(), json!({"path":a[0]}))
        }
        "mv" => {
            need(2, "source or destination")?;
            ("fs.move".into(), json!({"path":a[0],"destination":a[1]}))
        }
        "sync" | "rebuild" => ("fs.sync".into(), json!({})),
        "put" | "upload" => {
            need(1, "paths")?;
            (
                "transfer.put".into(),
                json!({"paths":a,"parent":o.to,"wrap":o.wrap}),
            )
        }
        "get" | "download" => {
            need(1, "file")?;
            ("transfer.get".into(), json!({"path":a[0],"dest":o.out}))
        }
        "cat" => {
            need(1, "file")?;
            ("transfer.cat".into(), json!({"path":a[0]}))
        }
        "drive" => drive_request(a, o)?,
        "vault" => vault_request(a, o)?,
        "mount" => mount_request(a)?,
        other => bail!("unknown command '{other}'\n\n{USAGE}"),
    })
}

fn drive_request(a: &[String], o: &Opts) -> Result<(String, Value)> {
    let sub = a.first().map(String::as_str).unwrap_or("list");
    Ok(match sub {
        "list" => ("drive.list".into(), json!({})),
        "use" => (
            "drive.use".into(),
            json!({"drive":a.get(1).context("drive use needs a drive")?}),
        ),
        "create" => (
            "drive.create".into(),
            json!({"title":a.get(1).context("drive create needs a title")?,"shared":o.shared,"require_approval":o.approval}),
        ),
        "join" => (
            "drive.join".into(),
            json!({"link":a.get(1).context("drive join needs an invite")?}),
        ),
        "link" => ("drive.link".into(), json!({"require_approval":o.approval})),
        "pending" | "requests" => ("drive.requests".into(), json!({})),
        "approve" | "deny" => {
            let uid: i64 = a.get(1).context("missing user id")?.parse()?;
            let ah: i64 = a.get(2).context("missing access hash")?.parse()?;
            (
                format!("drive.{sub}"),
                json!({"user_id":uid,"access_hash":ah}),
            )
        }
        "leave" => (
            "drive.leave".into(),
            json!({"drive":a.get(1).context("drive leave needs a drive")?}),
        ),
        _ => bail!("unknown drive subcommand '{sub}'"),
    })
}
fn vault_request(a: &[String], o: &Opts) -> Result<(String, Value)> {
    let sub = a.first().map(String::as_str).unwrap_or("status");
    Ok(match sub {
        "status" => ("vault.status".into(), json!({})),
        "unlock" => {
            let pw = if o.non_interactive {
                a.get(1)
                    .cloned()
                    .context("vault unlock needs a password in --non-interactive mode")?
            } else {
                prompt("vault password: ")?
            };
            ("vault.unlock".into(), json!({"password":pw}))
        }
        "lock" => ("vault.lock".into(), json!({})),
        _ => bail!("unknown vault subcommand '{sub}'"),
    })
}
fn mount_request(a: &[String]) -> Result<(String, Value)> {
    let sub = a.first().map(String::as_str).unwrap_or("status");
    Ok(match sub {
        "start" => (
            "mount.start".into(),
            json!({"dir":a.get(1).context("mount start needs a directory")?}),
        ),
        "status" => ("mount.status".into(), json!({})),
        "stop" => ("mount.stop".into(), json!({})),
        _ => bail!("unknown mount subcommand '{sub}'"),
    })
}

fn daemon_cmd(args: &[String], o: Opts) -> Result<()> {
    match args.first().map(String::as_str).unwrap_or("status") {
        "start" => {
            server::start_detached()?;
            print_out(o.json, json!({"started":true}), || {
                println!("daemon started")
            });
        }
        "status" => {
            let payload = request("daemon.status", json!({"timeout":3}), false)
                .ok()
                .filter(|f| f.ok)
                .map(|f| f.payload)
                .unwrap_or_else(|| json!({"running":false}));
            print_out(o.json, payload.clone(), || {
                if payload.get("running") == Some(&json!(false)) {
                    println!("daemon not running");
                } else {
                    println!("daemon running");
                }
            });
        }
        "stop" => {
            let f = request("daemon.shutdown", json!({"timeout":5}), false)?;
            if !f.ok {
                bail!("daemon shutdown failed");
            }
            println!("daemon stopped");
        }
        "restart" => {
            let _ = request("daemon.shutdown", json!({"timeout":5}), false);
            std::thread::sleep(Duration::from_millis(300));
            server::start_detached()?;
            println!("daemon restarted");
        }
        s => bail!("unknown daemon subcommand '{s}'"),
    }
    Ok(())
}

fn request(command: &str, payload: Value, binary_events: bool) -> Result<Frame> {
    use base64::Engine as _;
    use interprocess::TryClone as _;
    let stream = socket::connect().context("connect to tdrive daemon")?;
    let read = stream.try_clone()?;
    let mut reader = BufReader::new(read);
    let mut writer = stream;
    let req = Request {
        id: uuid::Uuid::new_v4().to_string(),
        version: PROTOCOL_VERSION,
        command: command.into(),
        payload,
    };
    protocol::write_json_line(&mut writer, &req)?;
    let mut stdout = std::io::stdout().lock();
    loop {
        let frame: Frame =
            protocol::read_json_line(&mut reader)?.context("daemon closed connection")?;
        if frame.kind == "event" {
            if let Some(ev) = &frame.event {
                match ev.name.as_str() {
                    "cat" if binary_events => {
                        if let Some(s) = ev.data.get("data").and_then(Value::as_str) {
                            stdout
                                .write_all(&base64::engine::general_purpose::STANDARD.decode(s)?)?;
                            stdout.flush()?;
                        }
                    }
                    "transfer" => {
                        let label = ev
                            .data
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or("transfer");
                        let total = ev.data.get("total").and_then(Value::as_i64).unwrap_or(0);
                        let sent = ev.data.get("sent").and_then(Value::as_i64).unwrap_or(0);
                        if total > 0 {
                            eprintln!("… {label} {}%", sent * 100 / total);
                        }
                    }
                    "status" => eprintln!(
                        "{}",
                        ev.data.get("message").and_then(Value::as_str).unwrap_or("")
                    ),
                    _ => {}
                }
            }
            continue;
        }
        return Ok(frame);
    }
}

fn render(cmd: &str, p: &Value, json_mode: bool) {
    if json_mode && cmd != "cat" {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"ok":true,"payload":p})).unwrap()
        );
        return;
    }
    match cmd {
        "drives" => {
            for d in p["drives"].as_array().into_iter().flatten() {
                println!(
                    "{}\t{}\t{}{}",
                    d["id"],
                    d["kind"].as_str().unwrap_or(""),
                    d["title"].as_str().unwrap_or(""),
                    if d["active"].as_bool().unwrap_or(false) {
                        "\tactive"
                    } else {
                        ""
                    }
                );
            }
        }
        "ls" => {
            for e in p["entries"].as_array().into_iter().flatten() {
                if e["kind"] == "folder" {
                    println!("{}/", e["name"].as_str().unwrap_or(""));
                } else {
                    println!(
                        "{:>10}  {}",
                        human(e["size"].as_i64().unwrap_or(0)),
                        e["name"].as_str().unwrap_or("")
                    );
                }
            }
        }
        "find" => {
            for e in p["entries"].as_array().into_iter().flatten() {
                println!("{}", e["path"].as_str().unwrap_or(""));
            }
        }
        "pwd" => println!("{}", p["cwd"].as_str().unwrap_or("/")),
        "cd" => println!("{}", p["cwd"].as_str().unwrap_or("/")),
        "whoami" => println!(
            "{}\t{}\t{}",
            p["user_id"],
            p["username"].as_str().unwrap_or(""),
            p["display_name"].as_str().unwrap_or("")
        ),
        "vault" => println!(
            "configured={} unlocked={}",
            p["configured"].as_bool().unwrap_or(false),
            p["unlocked"].as_bool().unwrap_or(false)
        ),
        _ => println!("done"),
    }
}

fn print_out(json_mode: bool, v: Value, text: impl FnOnce()) {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
    } else {
        text();
    }
}
fn human(n: i64) -> String {
    const U: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n}B")
    } else {
        format!("{v:.1}{}", U[i])
    }
}
fn prompt(label: &str) -> Result<String> {
    eprint!("{label}");
    std::io::stderr().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().into())
}

fn manifest() -> Value {
    json!({"schema_version":1,"protocol":PROTOCOL_VERSION,"exit_codes":{"0":"success","1":"operation failure","2":"invalid request","3":"interaction/auth required","4":"not found","5":"confirmation required","6":"timeout/unavailable"},"commands":[
        "daemon start|status|stop|restart","version","commands","login","logout","whoami","status","accounts",
        "drives","drive list|use|create|join|link|pending|requests|approve|deny|leave",
        "pwd","cd","ls","find","mkdir","rm","restore","mv","put","get","cat","sync","rebuild",
        "vault status|unlock|lock","mount start|status|stop","upload","download","update"
    ]})
}

fn update_cli(check_only: bool) -> Result<()> {
    println!(
        "tdrive v{} — checking for updates…",
        crate::updater::CURRENT_VERSION
    );
    match crate::updater::check_for_update()? {
        None => println!("already up to date (v{})", crate::updater::CURRENT_VERSION),
        Some(info) => {
            println!("update available: v{} ({})", info.version, info.html_url);
            if check_only {
                return Ok(());
            }
            match crate::updater::download_and_launch(&info)? {
                Some(path) => println!("launched installer: {}", path.display()),
                None => println!("opened release page in browser"),
            }
        }
    }
    Ok(())
}

fn login_foreground() -> Result<()> {
    let _lock = config::instance_lock()
        .context("another tdrive instance is running — close the GUI/daemon first")?;
    let cfg = config::AppConfig::load()?
        .context("no config — run the GUI once to enter api_id/api_hash")?;
    let handle = crate::tg::spawn();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let tx = handle.tx;
        let rx = handle.rx;
        loop {
            match rx.recv().await.map_err(|_| anyhow!("worker gone"))? {
                Event::Connected { authorized: true } => {
                    println!("already signed in");
                    return Ok(());
                }
                Event::Connected { .. } => {
                    let phone = prompt("phone (with country code): ")?;
                    tx.send(Command::RequestCode { phone })?;
                }
                Event::CodeSent => tx.send(Command::SubmitCode {
                    code: prompt("login code: ")?,
                })?,
                Event::NeedPassword { hint } => {
                    let label = if hint.is_empty() {
                        "2FA password: ".into()
                    } else {
                        format!("2FA password (hint: {hint}): ")
                    };
                    tx.send(Command::SubmitPassword {
                        password: prompt(&label)?,
                    })?;
                }
                Event::SignedIn { name } => {
                    println!("signed in as {name}");
                    return Ok(());
                }
                Event::Error { context, message } => bail!("{context}: {message}"),
                _ => {}
            }
        }
    })?;
    let _ = cfg;
    Ok(())
}

fn accounts(o: Opts) -> Result<()> {
    let registry = config::init_accounts()?;
    if o.switch.is_none() && o.remove.is_none() {
        for a in &registry.accounts {
            println!(
                "{}\t{}{}",
                a.id,
                a.label,
                if registry.active.as_deref() == Some(a.id.as_str()) {
                    "\tactive"
                } else {
                    ""
                }
            );
        }
        return Ok(());
    }
    let _lock = config::instance_lock()
        .context("another tdrive instance is running — close the GUI/daemon first")?;
    let handle = crate::tg::spawn();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        if let Some(id) = o.switch {
            handle.tx.send(Command::SwitchAccount { id })?;
        }
        if let Some(id) = o.remove {
            handle.tx.send(Command::RemoveAccount { id })?;
        }
        loop {
            match rx_event(&handle.rx).await? {
                Event::Accounts { .. } => {
                    println!("done");
                    return Ok(());
                }
                Event::Error { context, message } => bail!("{context}: {message}"),
                _ => {}
            }
        }
    })
}

async fn rx_event(rx: &async_channel::Receiver<Event>) -> Result<Event> {
    rx.recv().await.map_err(|_| anyhow!("worker gone"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_global_flags_and_positional_args() {
        let (cmd, args, o) = parse(vec![
            "put".into(),
            "a.txt".into(),
            "--json".into(),
            "--drive-id".into(),
            "42".into(),
            "--yes".into(),
            "--timeout".into(),
            "9".into(),
            "--to".into(),
            "docs".into(),
        ])
        .unwrap();
        assert_eq!(cmd, "put");
        assert_eq!(args, vec!["a.txt"]);
        assert!(o.json && o.yes);
        assert_eq!(o.drive.as_deref(), Some("42"));
        assert_eq!(o.timeout, 9);
        assert_eq!(o.to.as_deref(), Some("docs"));
    }

    #[test]
    fn maps_legacy_commands_to_daemon_requests() {
        let o = Opts::default();
        assert_eq!(
            request_for("upload", &["x".into()], &o).unwrap().0,
            "transfer.put"
        );
        assert_eq!(
            request_for("download", &["x".into()], &o).unwrap().0,
            "transfer.get"
        );
        assert_eq!(
            request_for("restore", &["x".into()], &o).unwrap().0,
            "fs.restore"
        );
        assert!(request_for("mv", &["x".into()], &o).is_err());
    }

    #[test]
    fn machine_manifest_is_schema_versioned() {
        let m = manifest();
        assert_eq!(m["schema_version"], 1);
        assert_eq!(m["protocol"], PROTOCOL_VERSION);
        assert!(
            m["commands"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c.as_str().unwrap().contains("approve"))
        );
    }
}
