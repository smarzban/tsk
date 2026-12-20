//! Shared HTTPS fetch policy and system tool paths used by update checks, updater, and dispatch.

#[cfg(unix)]
use std::path::Path;
#[cfg(any(unix, windows))]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;

#[cfg(unix)]
pub const CURL_ENV: &str = "TSK_UPDATE_CURL";
#[cfg(unix)]
pub const CURL_PATH: &str = "/usr/bin/curl";

/// One curl policy for every Unix fetch the binary makes: HTTPS only (also across
/// redirects), TLS 1.2 or newer, fail on HTTP errors, quiet, follow redirects, bounded time.
#[cfg(unix)]
pub fn hardened_curl(curl: &Path, max_time_secs: u32) -> Command {
    let mut command = Command::new(curl);
    command.args([
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "-fsSL",
        "--max-time",
    ]);
    command.arg(max_time_secs.to_string());
    command
}

/// The curl the Unix release check and `tsk update` share: `TSK_UPDATE_CURL` when set,
/// else the system binary. Never a bare `curl` looked up on `PATH`.
#[cfg(unix)]
pub fn curl_path() -> Result<PathBuf, String> {
    configured_curl_path(std::env::var_os(CURL_ENV).map(PathBuf::from))
}

#[cfg(unix)]
pub fn configured_curl_path(configured: Option<PathBuf>) -> Result<PathBuf, String> {
    match configured {
        Some(path) if path.is_absolute() => Ok(path),
        Some(_) => Err(format!("{CURL_ENV} must be an absolute path")),
        None => Ok(PathBuf::from(CURL_PATH)),
    }
}

#[cfg(windows)]
pub fn windows_powershell_path() -> Result<PathBuf, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buffer = vec![0_u16; 32_768];
    // SAFETY: buffer is writable for the supplied length. GetSystemDirectoryW writes at most
    // that many UTF-16 code units and does not retain the pointer.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 {
        return Err(format!(
            "could not locate the Windows system directory: {}",
            std::io::Error::last_os_error()
        ));
    }
    if length as usize >= buffer.len() {
        return Err("the Windows system directory path is too long".to_string());
    }
    buffer.truncate(length as usize);
    let path =
        PathBuf::from(OsString::from_wide(&buffer)).join("WindowsPowerShell/v1.0/powershell.exe");
    if path.is_absolute() && path.is_file() {
        Ok(path)
    } else {
        Err(format!(
            "Windows PowerShell was not found at {}",
            path.display()
        ))
    }
}

/// Download one small HTTPS resource with bounded redirects, time, and body size.
#[cfg(windows)]
pub fn download_https(url: &str, limit: u64, timeout_secs: u64) -> Result<Vec<u8>, String> {
    use std::time::Duration;
    use ureq::tls::{TlsConfig, TlsProvider};

    // ureq defaults to Rustls, which this build does not compile in: without an explicit
    // provider the first HTTPS request panics.
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .max_redirects(5)
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .user_agent(concat!("tsk/", env!("CARGO_PKG_VERSION")))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| format!("could not download {url}: {error}"))?;
    let body = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|error| format!("could not read {url}: {error}"))?;
    if body.is_empty() {
        return Err(format!("downloaded file from {url} is empty"));
    }
    Ok(body)
}
