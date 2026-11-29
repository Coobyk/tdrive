//! Platform endpoint construction and endpoint hygiene.

use anyhow::{Context, Result, anyhow};
use interprocess::local_socket::{Listener, ListenerOptions, Stream, prelude::*};
#[cfg(unix)]
use sha2::Digest as _;
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
pub fn endpoint() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::runtime_dir())
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("tdrive-{}", user_key()));
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let meta = std::fs::symlink_metadata(&dir)?;
        if meta.file_type().is_symlink() {
            return Err(anyhow!("refusing symlinked daemon socket directory"));
        }
    }
    Ok(dir.join("daemon.sock"))
}

#[cfg(unix)]
fn user_key() -> String {
    #[cfg(windows)]
    if let Ok(sid) = current_user_sid() {
        return hex::encode(sha2::Sha256::digest(sid.as_bytes()))[..16].to_string();
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into());
    hex::encode(sha2::Sha256::digest(user.as_bytes()))[..16].to_string()
}

#[cfg(windows)]
fn pipe_name() -> Result<String> {
    Ok(format!("TDrive-daemon-{}", current_user_sid()?))
}

#[cfg(windows)]
pub fn endpoint_display() -> Result<String> {
    Ok(format!(r"\.\pipe\{}", pipe_name()?))
}

#[cfg(unix)]
pub fn endpoint_display() -> Result<String> {
    Ok(endpoint()?.display().to_string())
}

pub fn listener() -> Result<(Listener, String)> {
    #[cfg(windows)]
    {
        use interprocess::os::windows::local_socket::ListenerOptionsExt as _;
        use interprocess::os::windows::security_descriptor::SecurityDescriptor;
        use widestring::U16CString;
        let sid = current_user_sid()?;
        let pipe = pipe_name()?;
        let name = pipe
            .as_str()
            .to_ns_name::<interprocess::local_socket::GenericNamespaced>()?;
        // A protected DACL granting GA only to the owning user's SID. Never log
        // the SID itself; it is a stable user identifier.
        let sddl = format!("D:P(A;;GA;;;{sid})");
        let wide = U16CString::from_str(sddl).context("invalid security descriptor")?;
        let sd =
            SecurityDescriptor::deserialize(&wide).context("invalid pipe security descriptor")?;
        let listener = ListenerOptions::new()
            .name(name)
            .security_descriptor(sd)
            .create_sync()
            .context("create daemon named pipe")?;
        return Ok((listener, endpoint_display()?));
    }
    #[cfg(unix)]
    {
        let path = endpoint()?;
        let _ = std::fs::remove_file(&path);
        let name = path
            .as_os_str()
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()?;
        let listener = ListenerOptions::new()
            .name(name)
            .create_sync()
            .context("create daemon unix socket")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        return Ok((listener, path.display().to_string()));
    }
}

pub fn connect() -> Result<Stream> {
    #[cfg(windows)]
    {
        let pipe = pipe_name()?;
        let name = pipe
            .as_str()
            .to_ns_name::<interprocess::local_socket::GenericNamespaced>()?;
        return Ok(Stream::connect(name).context("connect to daemon pipe")?);
    }
    #[cfg(unix)]
    {
        let path = endpoint()?;
        let name = path
            .as_os_str()
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()?;
        return Ok(Stream::connect(name).context("connect to daemon socket")?);
    }
}

pub fn cleanup_endpoint() {
    #[cfg(unix)]
    if let Ok(path) = endpoint() {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(windows)]
fn current_user_sid() -> Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    const TOKEN_QUERY: u32 = 0x0008;
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(anyhow!("OpenProcessToken failed"));
        }
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        if len == 0 {
            let _ = CloseHandle(token);
            return Err(anyhow!("token user size unavailable"));
        }
        let mut buf = vec![0u8; len as usize];
        if GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) == 0 {
            let _ = CloseHandle(token);
            return Err(anyhow!("GetTokenInformation failed"));
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut raw = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut raw) == 0 {
            let _ = CloseHandle(token);
            return Err(anyhow!("ConvertSidToStringSidW failed"));
        }
        let mut n = 0usize;
        while *raw.add(n) != 0 {
            n += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(raw, n));
        let _ = LocalFree(raw.cast());
        let _ = CloseHandle(token);
        if !sid.starts_with("S-") {
            return Err(anyhow!("invalid current-user SID"));
        }
        Ok(sid)
    }
}
