//! GitHub Releases auto-updater for TDrive (CLI & GPUI).
//!
//! Release discovery uses GitHub's API, but release metadata is never trusted from
//! that API directly. The updater downloads the signed `tdrive-update-manifest.json`
//! asset, verifies its Ed25519 signature and key-rotation state in
//! `update_manifest`, then verifies the artifact SHA-256 before launching it.

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::path::PathBuf;
use std::process::Command;

use crate::update_manifest::{
    MANIFEST_FILE_NAME, UpdateArtifact, UpdateManifest, load_trust_store, save_trust_store,
    select_artifact, verify_artifact_file, verify_manifest_json,
};
use crate::update_rollback::{default_update_root, trust_store_path};

pub const REPO: &str = "Coobyk/tdrive";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/Coobyk/tdrive/releases/latest";
const ALLOWED_DOWNLOAD_PREFIX: &str = "https://github.com/Coobyk/tdrive/releases/download/";

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub size: u64,
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub artifact: Option<UpdateArtifact>,
    pub mandatory: bool,
    pub min_version: Option<String>,
    pub changelog_url: Option<String>,
}

/// Parses a `vX.Y.Z` or `X.Y.Z` version string into `(major, minor, patch)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches('v');
    let base = clean.split(['-', '+']).next()?;
    let mut parts = base.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

pub fn is_trusted_download_url(url: &str) -> bool {
    url.starts_with(ALLOWED_DOWNLOAD_PREFIX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsInstallKind {
    Nsis,
    Msi,
    Portable,
}

#[cfg(target_os = "windows")]
pub fn detect_windows_install_kind() -> WindowsInstallKind {
    let Ok(exe) = std::env::current_exe() else {
        return WindowsInstallKind::Portable;
    };
    let Some(dir) = exe.parent() else {
        return WindowsInstallKind::Portable;
    };
    if dir.join("Uninstall.exe").exists() {
        return WindowsInstallKind::Nsis;
    }
    let lower = dir.to_string_lossy().to_ascii_lowercase();
    if lower.contains("\\program files\\tdrive") {
        return WindowsInstallKind::Msi;
    }
    WindowsInstallKind::Portable
}

fn gpui_platform_for(os: &str) -> String {
    match os {
        "windows" => "windows-x86_64".to_string(),
        "macos" => {
            if std::env::consts::ARCH == "aarch64" {
                "macos-aarch64".to_string()
            } else {
                "macos-x86_64".to_string()
            }
        }
        "linux" => "linux-x86_64".to_string(),
        other => format!("{other}-{}", std::env::consts::ARCH),
    }
}

fn gpui_preferred_kinds(os: &str, win_kind: WindowsInstallKind) -> Vec<&'static str> {
    match os {
        "windows" => match win_kind {
            WindowsInstallKind::Nsis => vec!["gpui-setup", "gpui-msi"],
            WindowsInstallKind::Msi => vec!["gpui-msi", "gpui-setup"],
            WindowsInstallKind::Portable => vec!["gpui-portable", "gpui-setup"],
        },
        "macos" => vec!["macos-dmg", "macos-tarball"],
        "linux" => vec!["linux-tarball"],
        _ => Vec::new(),
    }
}

pub fn select_update_artifact<'a>(
    manifest: &'a UpdateManifest,
    os: &str,
    win_kind: WindowsInstallKind,
) -> Option<&'a UpdateArtifact> {
    let platform = gpui_platform_for(os);
    select_artifact(manifest, &platform, &gpui_preferred_kinds(os, win_kind))
}

fn select_current_artifact(manifest: &UpdateManifest) -> Option<UpdateArtifact> {
    #[cfg(target_os = "windows")]
    let win_kind = detect_windows_install_kind();
    #[cfg(not(target_os = "windows"))]
    let win_kind = WindowsInstallKind::Portable;

    select_update_artifact(manifest, std::env::consts::OS, win_kind).cloned()
}

fn fetch_bytes(url: &str, max_time_secs: u32) -> Result<Vec<u8>> {
    if !is_trusted_download_url(url) && url != LATEST_RELEASE_API {
        bail!("refusing untrusted update URL: {url}");
    }
    let output = curl_command()
        .args([
            "-fsSL",
            "--max-time",
            &max_time_secs.to_string(),
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: tdrive/{CURRENT_VERSION}"),
            url,
        ])
        .output()
        .with_context(|| format!("failed to run curl for {url}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("update download failed: {}", stderr.trim());
    }
    Ok(output.stdout)
}

/// Checks GitHub Releases for a newer version than `CURRENT_VERSION`. A newer
/// release is only returned after its signed manifest has verified against the
/// pinned key ring; unsigned legacy releases are not installable automatically.
pub fn check_for_update() -> Result<Option<UpdateInfo>> {
    let release: GithubRelease = serde_json::from_slice(&fetch_bytes(LATEST_RELEASE_API, 15)?)
        .context("invalid GitHub release JSON")?;
    let latest_ver = release.tag_name.trim_start_matches('v').to_string();
    if !is_newer(&latest_ver, CURRENT_VERSION) {
        return Ok(None);
    }

    let manifest_asset = release
        .assets
        .iter()
        .find(|a| a.name == MANIFEST_FILE_NAME)
        .ok_or_else(|| anyhow!("newer release has no signed update manifest"))?;
    let manifest_bytes = fetch_bytes(&manifest_asset.browser_download_url, 15)?;

    let update_root = default_update_root()?;
    let trust_path = trust_store_path(&update_root);
    let trust = load_trust_store(&trust_path)?;
    let verified = verify_manifest_json(&manifest_bytes, &trust)?;
    if verified.updated_trust != trust {
        save_trust_store(&trust_path, &verified.updated_trust)?;
    }
    let manifest = verified.manifest;
    if manifest.version != latest_ver || manifest.tag != release.tag_name {
        bail!("signed update manifest does not match the latest GitHub release");
    }

    let artifact = select_current_artifact(&manifest);
    Ok(Some(UpdateInfo {
        version: manifest.version,
        tag: manifest.tag,
        html_url: release.html_url,
        notes: release.body,
        artifact,
        mandatory: manifest.mandatory,
        min_version: manifest.min_version,
        changelog_url: manifest.changelog_url,
    }))
}

/// Downloads the signed release artifact to a temp directory, verifies its exact
/// size and SHA-256 digest, and launches it. Returns the downloaded path (or opens
/// the release URL when no automatic artifact exists).
pub fn download_and_launch(info: &UpdateInfo) -> Result<Option<PathBuf>> {
    let Some(artifact) = &info.artifact else {
        open_url(&info.html_url)?;
        return Ok(None);
    };
    if !is_trusted_download_url(&artifact.url) {
        bail!("refusing untrusted update URL: {}", artifact.url);
    }

    let dir = std::env::temp_dir().join("tdrive-update");
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(&artifact.name);

    let status = curl_command()
        .args([
            "-fsSL",
            "--max-time",
            "300",
            "-H",
            &format!("User-Agent: tdrive/{CURRENT_VERSION}"),
            "-o",
        ])
        .arg(&dest)
        .arg(&artifact.url)
        .status()
        .context("failed to download update")?;

    if !status.success() {
        let _ = std::fs::remove_file(&dest);
        bail!("update download failed with status {status}");
    }

    if let Err(e) = verify_artifact_file(&dest, artifact) {
        let _ = std::fs::remove_file(&dest);
        return Err(e.context("downloaded update artifact failed verification"));
    }

    launch_installer(&dest)?;
    Ok(Some(dest))
}

fn curl_command() -> Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new("curl.exe");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::new("curl")
    }
}

fn launch_installer(path: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ext == "msi" {
            Command::new("msiexec.exe")
                .arg("/i")
                .arg(path)
                .arg("/passive")
                .arg("/norestart")
                .spawn()
                .context("failed to launch msiexec")?;
        } else if ext == "exe" {
            Command::new(path)
                .spawn()
                .context("failed to launch installer")?;
        } else {
            open_url(&path.to_string_lossy())?;
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .spawn()
            .context("failed to open update package")?;
        return Ok(());
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(parent) = path.parent() {
            let _ = Command::new("xdg-open").arg(parent).spawn();
        }
        Ok(())
    }
}

pub fn open_url(url: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map_err(|e| anyhow!("failed to open {url}: {e}"))?;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| anyhow!("failed to open {url}: {e}"))?;
        return Ok(());
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| anyhow!("failed to open {url}: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(name: &str, platform: &str, kind: &str) -> UpdateArtifact {
        UpdateArtifact {
            name: name.into(),
            platform: platform.into(),
            kind: kind.into(),
            url: format!("https://github.com/Coobyk/tdrive/releases/download/v0.4.0/{name}"),
            sha256: "0".repeat(64),
            size: 10,
        }
    }

    fn manifest_with(artifacts: Vec<UpdateArtifact>) -> UpdateManifest {
        let mut m = UpdateManifest::unsigned("0.4.0", "v0.4.0");
        m.key_id = "0".repeat(64);
        m.signature = "0".repeat(128);
        m.artifacts = artifacts;
        m
    }

    #[test]
    fn semver_comparison_handles_v_prefix_and_prerelease() {
        assert!(is_newer("v0.3.10", "0.3.9"));
        assert!(is_newer("0.4.0", "0.3.9"));
        assert!(is_newer("1.0.0", "0.9.99"));
        assert!(!is_newer("v0.3.9", "0.3.9"));
        assert!(!is_newer("0.3.8", "0.3.9"));
    }

    #[test]
    fn trusted_url_validation_rejects_foreign_hosts() {
        assert!(is_trusted_download_url(
            "https://github.com/Coobyk/tdrive/releases/download/v0.3.10/tdrive-windows-x86_64-0.3.10.msi"
        ));
        assert!(!is_trusted_download_url(
            "https://evil.example.com/tdrive-windows-x86_64-0.3.10.msi"
        ));
    }

    #[test]
    fn selects_correct_gpui_signed_artifact_ignoring_winui_artifacts() {
        let manifest = manifest_with(vec![
            artifact(
                "tdrive-windows-x86_64-winui-setup-0.4.0.exe",
                "windows-x86_64",
                "winui-setup",
            ),
            artifact(
                "tdrive-windows-x86_64-setup-0.4.0.exe",
                "windows-x86_64",
                "gpui-setup",
            ),
            artifact(
                "tdrive-windows-x86_64-0.4.0.msi",
                "windows-x86_64",
                "gpui-msi",
            ),
            artifact(
                "tdrive-macos-aarch64-0.4.0.dmg",
                "macos-aarch64",
                "macos-dmg",
            ),
        ]);

        assert_eq!(
            select_update_artifact(&manifest, "windows", WindowsInstallKind::Msi)
                .unwrap()
                .name,
            "tdrive-windows-x86_64-0.4.0.msi"
        );
        assert_eq!(
            select_update_artifact(&manifest, "windows", WindowsInstallKind::Nsis)
                .unwrap()
                .name,
            "tdrive-windows-x86_64-setup-0.4.0.exe"
        );
        if std::env::consts::ARCH == "aarch64" {
            assert_eq!(
                select_update_artifact(&manifest, "macos", WindowsInstallKind::Portable)
                    .unwrap()
                    .name,
                "tdrive-macos-aarch64-0.4.0.dmg"
            );
        }
    }
}
