//! Update staging, first-run handshake, and rollback state machine.
//!
//! The cryptography-independent parts are pure and testable: time is injected into
//! the state-machine functions, while filesystem operations are confined to the
//! caller-provided update root and install directory.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::update_manifest::atomic_write;

pub const ROLLBACK_WINDOW_SECS: u64 = 15 * 60;
pub const MAX_LAUNCH_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RollbackStatus {
    Pending,
    Healthy,
    RollbackRequired,
    RolledBack,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RollbackState {
    pub schema: String,
    pub status: RollbackStatus,
    pub previous_version: String,
    pub new_version: String,
    pub install_dir: PathBuf,
    pub previous_dir: PathBuf,
    pub started_at_unix: u64,
    pub updated_at_unix: u64,
    pub launch_attempts: u32,
    pub max_launch_attempts: u32,
    pub rollback_window_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupAction {
    NoPendingUpdate,
    InstallerPending,
    BeginAttempt,
    Healthy,
    RollbackRequired,
    RolledBack,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupAssessment {
    pub action: StartupAction,
    pub attempt: u32,
    pub reason: Option<String>,
}

impl StartupAssessment {
    fn new(action: StartupAction, attempt: u32) -> Self {
        Self {
            action,
            attempt,
            reason: None,
        }
    }

    fn with_reason(action: StartupAction, attempt: u32, reason: impl Into<String>) -> Self {
        Self {
            action,
            attempt,
            reason: Some(reason.into()),
        }
    }
}

pub fn default_update_root() -> Result<PathBuf> {
    Ok(crate::config::app_data_dir()?.join("updates"))
}

pub fn trust_store_path(update_root: &Path) -> PathBuf {
    update_root.join("trust-store.json")
}

pub fn rollback_state_path(update_root: &Path) -> PathBuf {
    update_root.join("rollback-state.json")
}

pub fn staging_dir(update_root: &Path) -> PathBuf {
    update_root.join("staging")
}

pub fn previous_dir(update_root: &Path) -> PathBuf {
    staging_dir(update_root).join(".previous")
}

pub fn first_run_marker_path(update_root: &Path) -> PathBuf {
    staging_dir(update_root).join(".first-run-ok")
}

pub fn rollback_complete_path(update_root: &Path) -> PathBuf {
    staging_dir(update_root).join(".rollback-complete")
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Copies the currently installed payload into `<update root>/staging/.previous`
/// and records a pending rollback transaction. The copy is built beside the final
/// directory and renamed into place so a crash does not leave a partial `.previous`.
pub fn begin_update(
    update_root: &Path,
    install_dir: &Path,
    previous_version: &str,
    new_version: &str,
) -> Result<RollbackState> {
    begin_update_at(
        update_root,
        install_dir,
        previous_version,
        new_version,
        now_unix(),
    )
}

pub fn begin_update_at(
    update_root: &Path,
    install_dir: &Path,
    previous_version: &str,
    new_version: &str,
    now: u64,
) -> Result<RollbackState> {
    if !install_dir.is_dir() {
        bail!("install directory does not exist: {}", install_dir.display());
    }
    let staging = staging_dir(update_root);
    std::fs::create_dir_all(&staging)?;
    let previous = previous_dir(update_root);
    let tmp = staging.join(format!(".previous.tmp-{}", std::process::id()));
    let old = staging.join(".previous.old");
    remove_dir_if_exists(&tmp)?;
    remove_dir_if_exists(&old)?;

    copy_dir_recursive(install_dir, &tmp).with_context(|| {
        format!(
            "failed to copy current installation {} into rollback staging",
            install_dir.display()
        )
    })?;

    if previous.exists() {
        std::fs::rename(&previous, &old).with_context(|| {
            format!("failed to move old rollback backup {}", previous.display())
        })?;
    }
    if let Err(e) = std::fs::rename(&tmp, &previous) {
        let _ = remove_dir_if_exists(&tmp);
        if old.exists() {
            let _ = std::fs::rename(&old, &previous);
        }
        return Err(e).context("failed to finalize rollback backup");
    }
    remove_dir_if_exists(&old)?;
    let _ = std::fs::remove_file(first_run_marker_path(update_root));
    let _ = std::fs::remove_file(rollback_complete_path(update_root));

    let state = RollbackState {
        schema: "tdrive.update-rollback/v1".to_string(),
        status: RollbackStatus::Pending,
        previous_version: previous_version.to_string(),
        new_version: new_version.to_string(),
        install_dir: install_dir.to_path_buf(),
        previous_dir: previous,
        started_at_unix: now,
        updated_at_unix: now,
        launch_attempts: 0,
        max_launch_attempts: MAX_LAUNCH_ATTEMPTS,
        rollback_window_secs: ROLLBACK_WINDOW_SECS,
    };
    save_state(update_root, &state)?;
    Ok(state)
}

fn remove_dir_if_exists(path: &Path) -> Result<()> {
    if path.exists() {
        std::fs::remove_dir_all(path)
            .with_context(|| format!("failed to remove {}", path.display()))?;
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&path, &target).with_context(|| {
                format!("failed to copy {} to {}", path.display(), target.display())
            })?;
        }
    }
    Ok(())
}

fn load_state(update_root: &Path) -> Result<Option<RollbackState>> {
    let path = rollback_state_path(update_root);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let state: RollbackState =
                serde_json::from_slice(&bytes).context("invalid rollback state JSON")?;
            if state.schema != "tdrive.update-rollback/v1" {
                bail!("unsupported rollback state schema");
            }
            Ok(Some(state))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("failed to read rollback state"),
    }
}

fn save_state(update_root: &Path, state: &RollbackState) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(state)?;
    atomic_write(&rollback_state_path(update_root), &bytes)
}

/// Evaluates the post-relaunch handshake. A new build gets a bounded number of
/// launch attempts and a bounded wall-clock window to call `mark_startup_success`.
pub fn evaluate_startup(update_root: &Path, current_version: &str) -> Result<StartupAssessment> {
    evaluate_startup_at(update_root, current_version, now_unix())
}

pub fn evaluate_startup_at(
    update_root: &Path,
    current_version: &str,
    now: u64,
) -> Result<StartupAssessment> {
    let Some(mut state) = load_state(update_root)? else {
        return Ok(StartupAssessment::new(StartupAction::NoPendingUpdate, 0));
    };

    if rollback_complete_path(update_root).exists()
        && current_version.trim_start_matches('v') == state.previous_version
    {
        state.status = RollbackStatus::RolledBack;
        state.updated_at_unix = now;
        save_state(update_root, &state)?;
        let _ = std::fs::remove_file(rollback_complete_path(update_root));
        let _ = remove_dir_if_exists(&state.previous_dir);
        return Ok(StartupAssessment::new(
            StartupAction::RolledBack,
            state.launch_attempts,
        ));
    }

    match state.status {
        RollbackStatus::Healthy | RollbackStatus::RolledBack | RollbackStatus::Cancelled => {
            return Ok(StartupAssessment::new(
                StartupAction::NoPendingUpdate,
                state.launch_attempts,
            ));
        }
        RollbackStatus::RollbackRequired => {
            return Ok(StartupAssessment::with_reason(
                StartupAction::RollbackRequired,
                state.launch_attempts,
                "rollback was already required",
            ));
        }
        RollbackStatus::Pending => {}
    }

    let current = current_version.trim_start_matches('v');
    if current == state.previous_version {
        let elapsed = now.saturating_sub(state.started_at_unix);
        if elapsed > state.rollback_window_secs {
            state.status = RollbackStatus::Cancelled;
            state.updated_at_unix = now;
            save_state(update_root, &state)?;
            return Ok(StartupAssessment::with_reason(
                StartupAction::Cancelled,
                state.launch_attempts,
                "installer did not replace the previous version before the rollback window expired",
            ));
        }
        return Ok(StartupAssessment::new(
            StartupAction::InstallerPending,
            state.launch_attempts,
        ));
    }

    if current != state.new_version {
        state.status = RollbackStatus::RollbackRequired;
        state.updated_at_unix = now;
        save_state(update_root, &state)?;
        return Ok(StartupAssessment::with_reason(
            StartupAction::RollbackRequired,
            state.launch_attempts,
            format!(
                "unexpected version {current} after update; expected {} or {}",
                state.new_version, state.previous_version
            ),
        ));
    }

    if first_run_marker_path(update_root).exists() {
        state.status = RollbackStatus::Healthy;
        state.updated_at_unix = now;
        save_state(update_root, &state)?;
        let _ = remove_dir_if_exists(&state.previous_dir);
        return Ok(StartupAssessment::new(
            StartupAction::Healthy,
            state.launch_attempts,
        ));
    }

    let elapsed = now.saturating_sub(state.started_at_unix);
    let next_attempt = state.launch_attempts.saturating_add(1);
    if elapsed > state.rollback_window_secs {
        state.status = RollbackStatus::RollbackRequired;
        state.updated_at_unix = now;
        save_state(update_root, &state)?;
        return Ok(StartupAssessment::with_reason(
            StartupAction::RollbackRequired,
            state.launch_attempts,
            "new version did not complete its first-run handshake within the rollback window",
        ));
    }
    if next_attempt > state.max_launch_attempts {
        state.status = RollbackStatus::RollbackRequired;
        state.updated_at_unix = now;
        save_state(update_root, &state)?;
        return Ok(StartupAssessment::with_reason(
            StartupAction::RollbackRequired,
            state.launch_attempts,
            "new version exceeded the crash-loop launch budget",
        ));
    }

    state.launch_attempts = next_attempt;
    state.updated_at_unix = now;
    save_state(update_root, &state)?;
    Ok(StartupAssessment::new(
        StartupAction::BeginAttempt,
        next_attempt,
    ))
}

/// Writes the first-run marker and completes the pending handshake. The backup is
/// removed only after the marker and state have both been persisted.
pub fn mark_startup_success(update_root: &Path, current_version: &str) -> Result<bool> {
    let now = now_unix();
    let Some(mut state) = load_state(update_root)? else {
        return Ok(false);
    };
    if state.status != RollbackStatus::Pending
        || current_version.trim_start_matches('v') != state.new_version
    {
        return Ok(false);
    }
    let marker = serde_json::json!({
        "schema": "tdrive.update-first-run/v1",
        "version": state.new_version,
        "written_at_unix": now,
    });
    atomic_write(
        &first_run_marker_path(update_root),
        serde_json::to_vec_pretty(&marker)?.as_slice(),
    )?;
    state.status = RollbackStatus::Healthy;
    state.updated_at_unix = now;
    save_state(update_root, &state)?;
    remove_dir_if_exists(&state.previous_dir)?;
    Ok(true)
}

/// Writes and launches a detached rollback script. The caller must exit immediately
/// after this function succeeds; the script waits for the process, atomically moves
/// the current install aside, restores `.previous`, and relaunches the entry exe.
#[cfg(target_os = "windows")]
pub fn launch_rollback(update_root: &Path, pid: u32) -> Result<PathBuf> {
    use std::os::windows::process::CommandExt;

    let Some(state) = load_state(update_root)? else {
        bail!("no rollback state exists");
    };
    if state.status != RollbackStatus::RollbackRequired {
        bail!("rollback is not required by the update state machine");
    }
    if !state.previous_dir.is_dir() {
        bail!(
            "rollback backup is missing: {}",
            state.previous_dir.display()
        );
    }

    let script_path = staging_dir(update_root).join(format!("rollback-{pid}.ps1"));
    let install = state.install_dir.to_string_lossy().replace('\'', "''");
    let previous = state.previous_dir.to_string_lossy().replace('\'', "''");
    let replaced = state
        .install_dir
        .with_file_name(format!(
            "{}.rollback-replaced",
            state
                .install_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("TDrive WinUI")
        ))
        .to_string_lossy()
        .replace('\'', "''");
    let complete = rollback_complete_path(update_root)
        .to_string_lossy()
        .replace('\'', "''");
    let script_self = script_path.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         Wait-Process -Id {pid} -Timeout 30 -ErrorAction SilentlyContinue\n\
         Start-Sleep -Milliseconds 500\n\
         $previous = '{previous}'\n\
         $dest = '{install}'\n\
         $replaced = '{replaced}'\n\
         $complete = '{complete}'\n\
         try {{\n\
           if (-not (Test-Path -LiteralPath $previous)) {{ throw 'rollback backup is missing' }}\n\
           if (Test-Path -LiteralPath $replaced) {{ Remove-Item -LiteralPath $replaced -Recurse -Force }}\n\
           if (Test-Path -LiteralPath $dest) {{ Move-Item -LiteralPath $dest -Destination $replaced }}\n\
           try {{\n\
             New-Item -ItemType Directory -Force -Path $dest | Out-Null\n\
             Copy-Item -Path (Join-Path $previous '*') -Destination $dest -Recurse -Force\n\
           }} catch {{\n\
             if (Test-Path -LiteralPath $dest) {{ Remove-Item -LiteralPath $dest -Recurse -Force -ErrorAction SilentlyContinue }}\n\
             if (Test-Path -LiteralPath $replaced) {{ Move-Item -LiteralPath $replaced -Destination $dest -ErrorAction SilentlyContinue }}\n\
             throw\n\
           }}\n\
           [System.IO.File]::WriteAllText($complete, 'rollback-complete')\n\
           if (Test-Path -LiteralPath $replaced) {{ Remove-Item -LiteralPath $replaced -Recurse -Force -ErrorAction SilentlyContinue }}\n\
           $exe = Join-Path $dest 'TDrive.WinUI.exe'\n\
           if (Test-Path -LiteralPath $exe) {{ Start-Process -FilePath $exe }}\n\
         }} catch {{\n\
           exit 1\n\
         }}\n\
         Remove-Item -LiteralPath '{script_self}' -Force -ErrorAction SilentlyContinue\n"
    );
    std::fs::write(&script_path, script)?;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("failed to launch rollback script")?;
    Ok(script_path)
}

#[cfg(not(target_os = "windows"))]
pub fn launch_rollback(_update_root: &Path, _pid: u32) -> Result<PathBuf> {
    bail!("automatic rollback launch is currently implemented for Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let unique = format!(
            "td-rollback-test-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::env::temp_dir().join(unique)
    }

    fn fixture(name: &str) -> (PathBuf, PathBuf) {
        let base = test_dir(name);
        let root = base.join("updates");
        let install = base.join("install");
        std::fs::create_dir_all(install.join("nested")).unwrap();
        std::fs::write(install.join("TDrive.WinUI.exe"), b"old-exe").unwrap();
        std::fs::write(install.join("nested/payload.bin"), b"old-payload").unwrap();
        (root, install)
    }

    fn cleanup(root: &Path, install: &Path) {
        if let Some(base) = root.parent() {
            let _ = std::fs::remove_dir_all(base);
        } else {
            let _ = std::fs::remove_dir_all(root);
            let _ = std::fs::remove_dir_all(install);
        }
    }

    #[test]
    fn begin_update_copies_previous_payload_atomically() {
        let (root, install) = fixture("begin");
        let state = begin_update_at(&root, &install, "0.3.0", "0.4.0", 100).unwrap();
        assert_eq!(state.status, RollbackStatus::Pending);
        assert_eq!(
            std::fs::read(state.previous_dir.join("TDrive.WinUI.exe")).unwrap(),
            b"old-exe"
        );
        assert_eq!(
            std::fs::read(state.previous_dir.join("nested/payload.bin")).unwrap(),
            b"old-payload"
        );
        assert!(rollback_state_path(&root).exists());
        cleanup(&root, &install);
    }

    #[test]
    fn successful_first_run_completes_handshake() {
        let (root, install) = fixture("healthy");
        let state = begin_update_at(&root, &install, "0.3.0", "0.4.0", 100).unwrap();
        let first = evaluate_startup_at(&root, "0.4.0", 110).unwrap();
        assert_eq!(first.action, StartupAction::BeginAttempt);
        assert_eq!(first.attempt, 1);
        assert!(mark_startup_success(&root, "0.4.0").unwrap());
        let second = evaluate_startup_at(&root, "0.4.0", 120).unwrap();
        assert_eq!(second.action, StartupAction::NoPendingUpdate);
        assert!(!state.previous_dir.exists());
        cleanup(&root, &install);
    }

    #[test]
    fn crash_loop_eventually_requires_rollback() {
        let (root, install) = fixture("crashloop");
        begin_update_at(&root, &install, "0.3.0", "0.4.0", 100).unwrap();
        for expected in 1..=3 {
            let assessment = evaluate_startup_at(&root, "0.4.0", 100 + expected as u64).unwrap();
            assert_eq!(assessment.action, StartupAction::BeginAttempt);
            assert_eq!(assessment.attempt, expected);
        }
        let assessment = evaluate_startup_at(&root, "0.4.0", 200).unwrap();
        assert_eq!(assessment.action, StartupAction::RollbackRequired);
        assert!(assessment.reason.unwrap().contains("crash-loop"));
        cleanup(&root, &install);
    }

    #[test]
    fn expired_first_run_window_requires_rollback() {
        let (root, install) = fixture("window");
        let state = begin_update_at(&root, &install, "0.3.0", "0.4.0", 100).unwrap();
        let assessment = evaluate_startup_at(&root, "0.4.0", 100 + state.rollback_window_secs + 1)
            .unwrap();
        assert_eq!(assessment.action, StartupAction::RollbackRequired);
        assert!(assessment.reason.unwrap().contains("rollback window"));
        cleanup(&root, &install);
    }

    #[test]
    fn old_version_while_installer_runs_does_not_consume_attempts() {
        let (root, install) = fixture("pending");
        begin_update_at(&root, &install, "0.3.0", "0.4.0", 100).unwrap();
        let assessment = evaluate_startup_at(&root, "0.3.0", 120).unwrap();
        assert_eq!(assessment.action, StartupAction::InstallerPending);
        assert_eq!(assessment.attempt, 0);
        let state: RollbackState = serde_json::from_slice(
            &std::fs::read(rollback_state_path(&root)).unwrap(),
        )
        .unwrap();
        assert_eq!(state.launch_attempts, 0);
        cleanup(&root, &install);
    }

    #[test]
    fn rollback_completion_is_recognized_on_previous_version() {
        let (root, install) = fixture("rolledback");
        let state = begin_update_at(&root, &install, "0.3.0", "0.4.0", 100).unwrap();
        std::fs::create_dir_all(staging_dir(&root)).unwrap();
        std::fs::write(rollback_complete_path(&root), b"rollback-complete").unwrap();
        let assessment = evaluate_startup_at(&root, "0.3.0", 150).unwrap();
        assert_eq!(assessment.action, StartupAction::RolledBack);
        assert!(!state.previous_dir.exists());
        cleanup(&root, &install);
    }

    #[test]
    fn unexpected_version_requires_rollback_immediately() {
        let (root, install) = fixture("mismatch");
        begin_update_at(&root, &install, "0.3.0", "0.4.0", 100).unwrap();
        let assessment = evaluate_startup_at(&root, "9.9.9", 110).unwrap();
        assert_eq!(assessment.action, StartupAction::RollbackRequired);
        assert!(assessment.reason.unwrap().contains("unexpected version"));
        cleanup(&root, &install);
    }
}
