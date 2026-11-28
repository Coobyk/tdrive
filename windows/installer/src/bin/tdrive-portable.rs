//! Single-file portable launcher stub for TDrive WinUI 3.
//! Unpacks the embedded payload once into `%LOCALAPPDATA%\TDrive\portable\<version>-<id>\`
//! and launches `TDrive.WinUI.exe` cleanly with zero console window.

#![windows_subsystem = "windows"]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tdrive_installer::bundle::{extract_bundle, read_attached_bundle};

fn show_error(msg: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let title: Vec<u16> = "TDrive Portable\0".encode_utf16().collect();
    let body: Vec<u16> = format!("{msg}\0").encode_utf16().collect();
    unsafe {
        MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

fn main() {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            show_error(&format!("Could not locate portable executable: {e}"));
            return;
        }
    };

    let bundle = match read_attached_bundle(&exe) {
        Ok(Some(b)) => b,
        Ok(None) => {
            show_error("This portable executable is missing its embedded payload.");
            return;
        }
        Err(e) => {
            show_error(&format!("Failed to read embedded payload: {e}"));
            return;
        }
    };

    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let cache_dir = local_app_data
        .join("TDrive")
        .join("portable")
        .join(format!("{}-{}", bundle.manifest.version, bundle.manifest.payload_id));
    let marker = cache_dir.join(".ready");
    let target_exe = cache_dir.join(&bundle.manifest.entry_exe);

    if !marker.exists() || !target_exe.exists() {
        let staging = cache_dir.with_extension("tmp");
        let _ = fs::remove_dir_all(&staging);
        if let Err(e) = extract_bundle(&exe, &bundle, &staging, |_, _, _| {}) {
            let _ = fs::remove_dir_all(&staging);
            show_error(&format!("Failed to unpack portable runtime: {e}"));
            return;
        }
        let _ = fs::write(staging.join(".ready"), &bundle.manifest.version);
        let _ = fs::remove_dir_all(&cache_dir);
        if let Err(e) = fs::rename(&staging, &cache_dir) {
            // Fallback: another launch may have unpacked concurrently.
            let _ = fs::remove_dir_all(&staging);
            if !target_exe.exists() {
                show_error(&format!("Failed to finalize portable cache: {e}"));
                return;
            }
        }
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = Command::new(&target_exe)
        .current_dir(&cache_dir)
        .args(args)
        .spawn()
    {
        show_error(&format!("Failed to launch {}: {e}", target_exe.display()));
    }
}
