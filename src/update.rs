//! Self-update checks (Windows): once a day (or on demand from the tray
//! menu / `--check-update`) fetch `latest.json` from the GitHub release,
//! and if it is newer, offer to download `oneshot-setup.exe`, verify its
//! SHA-256 against the manifest, and run it. The Inno Setup installer
//! closes the running daemon (`PrepareToInstall` in oneshot.iss), so the
//! hand-off is: spawn installer -> post WM_CLOSE to the tray window.
//!
//! Updates are fetched with WinHTTP (OS TLS stack) instead of an HTTP
//! crate, so the binary gains no TLS dependency. All networking happens
//! on a short-lived thread; the check/install outcome is reported back
//! to the single-threaded tray message loop via the WM_ONESHOT_* messages
//! below (the thread never touches tray state directly).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[allow(dead_code)]
pub const MANIFEST_URL: &str =
    "https://github.com/accusitive/oneshot/releases/latest/download/latest.json";
#[allow(dead_code)]
pub const SETUP_URL: &str =
    "https://github.com/accusitive/oneshot/releases/latest/download/oneshot-setup.exe";

// Posted to the tray window by worker threads. WPARAM carries `force`
// (1 = user asked explicitly, so "already up to date" is worth a balloon;
// 0 = background check, stay silent unless an update exists).
pub const WM_ONESHOT_UPDATE_AVAILABLE: u32 = 0x0400 + 201;
pub const WM_ONESHOT_UPDATE_NONE: u32 = 0x0400 + 202;
pub const WM_ONESHOT_UPDATE_ERROR: u32 = 0x0400 + 203;
pub const WM_ONESHOT_DOWNLOAD_STARTED: u32 = 0x0400 + 204;
pub const WM_ONESHOT_DOWNLOAD_FAILED: u32 = 0x0400 + 205;

const WM_CLOSE: u32 = 0x0010;
const CHECK_INTERVAL_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: (u32, u32, u32),
    pub version_str: String,
    pub sha256: String,
}

static PENDING: Mutex<Option<UpdateInfo>> = Mutex::new(None);
static STATUS: Mutex<Option<String>> = Mutex::new(None);
static CHECKING: AtomicBool = AtomicBool::new(false);
static DOWNLOADING: AtomicBool = AtomicBool::new(false);

pub fn take_pending() -> Option<UpdateInfo> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).take()
}

pub fn take_status() -> Option<String> {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).take()
}

pub fn current_version_str() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// `v1.2.3`, `1.2.3` and `1.2.3-beta` parse; anything else is rejected.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let core = s.split('-').next()?;
    let mut parts = core.split('.');
    let mut v = [0u32; 3];
    for slot in &mut v {
        *slot = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((v[0], v[1], v[2]))
}

pub fn is_newer(remote: (u32, u32, u32), current: (u32, u32, u32)) -> bool {
    remote > current
}

fn json_str<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let start = text.find(&needle)?;
    let rest = &text[start + needle.len()..];
    let rest = &rest[rest.find(':')? + 1..];
    let rest = rest.trim_start().strip_prefix('"')?;
    Some(&rest[..rest.find('"')?])
}

pub fn parse_manifest(text: &str) -> Option<UpdateInfo> {
    let version = parse_version(json_str(text, "version")?)?;
    let sha256 = json_str(text, "sha256")?;
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(UpdateInfo {
        version,
        version_str: format!("{}.{}.{}", version.0, version.1, version.2),
        sha256: sha256.to_ascii_lowercase(),
    })
}

/// Fetch the manifest and report the pending update, if any.
pub fn check() -> Result<Option<UpdateInfo>, String> {
    #[cfg(windows)]
    {
        let text = http_get(MANIFEST_URL, 64 * 1024)?;
        let text = String::from_utf8(text).map_err(|_| "manifest is not UTF-8".to_string())?;
        let info = parse_manifest(&text).ok_or_else(|| "cannot parse update manifest".to_string())?;
        let current = parse_version(current_version_str()).unwrap_or((0, 0, 0));
        Ok(if is_newer(info.version, current) { Some(info) } else { None })
    }
    #[cfg(not(windows))]
    Err("update checks are only supported on Windows".to_string())
}

/// `--check-update` entry point (see main.rs).
pub fn cli_check() -> i32 {
    match check() {
        Ok(Some(info)) => {
            println!(
                "Update available: oneshot {} (you have {})\n\
                 Right-click the oneshot tray icon and choose Update, or download it from:\n{}",
                info.version_str,
                current_version_str(),
                SETUP_URL
            );
            0
        }
        Ok(None) => {
            println!("oneshot {} is up to date.", current_version_str());
            0
        }
        Err(e) => {
            eprintln!("oneshot: update check failed: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// Background check / download drivers

fn last_check_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(std::path::PathBuf::from(base).join("oneshot").join("update-check.txt"))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn check_due() -> bool {
    let Some(path) = last_check_path() else { return true };
    let Ok(text) = std::fs::read_to_string(&path) else { return true };
    match text.trim().parse::<u64>() {
        Ok(last) => now_secs().saturating_sub(last) >= CHECK_INTERVAL_SECS,
        Err(_) => true,
    }
}

fn record_check() {
    if let Some(path) = last_check_path() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, now_secs().to_string());
    }
}

/// Spawn a background check. `hwnd_addr` is the tray window's HWND as
/// usize (the raw handle is not Send). No-op if a check is already running
/// or (when `force` is false) the last check was less than a day ago.
pub fn spawn_check(hwnd_addr: usize, force: bool) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let result = if !force && !check_due() {
            None // throttled: post nothing at all
        } else {
            record_check();
            match check() {
                Ok(Some(info)) => {
                    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
                    Some(WM_ONESHOT_UPDATE_AVAILABLE)
                }
                Ok(None) => Some(WM_ONESHOT_UPDATE_NONE),
                Err(e) => {
                    *STATUS.lock().unwrap_or_else(|x| x.into_inner()) = Some(e);
                    Some(WM_ONESHOT_UPDATE_ERROR)
                }
            }
        };
        CHECKING.store(false, Ordering::SeqCst);
        if let Some(msg) = result {
            post_to_tray(hwnd_addr, msg, force as usize);
        }
    });
}

/// Download the installer for `info`, verify it, launch it, then ask the
/// tray window to close so the installer can replace the running exe.
pub fn spawn_download(info: UpdateInfo, hwnd_addr: usize) {
    if DOWNLOADING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        post_to_tray(hwnd_addr, WM_ONESHOT_DOWNLOAD_STARTED, 0);
        match download_and_install(&info) {
            Ok(()) => post_to_tray(hwnd_addr, WM_CLOSE, 0),
            Err(e) => {
                *STATUS.lock().unwrap_or_else(|x| x.into_inner()) = Some(e);
                post_to_tray(hwnd_addr, WM_ONESHOT_DOWNLOAD_FAILED, 0);
            }
        }
        DOWNLOADING.store(false, Ordering::SeqCst);
    });
}

fn download_and_install(info: &UpdateInfo) -> Result<(), String> {
    #[cfg(windows)]
    {
        let bytes = http_get(SETUP_URL, 32 * 1024 * 1024)?;
        if sha256_hex(&bytes) != info.sha256 {
            return Err("downloaded installer failed its checksum; refusing to run it".to_string());
        }
        let path = std::env::temp_dir().join(format!("oneshot-setup-{}.exe", info.version_str));
        std::fs::write(&path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        std::process::Command::new(&path)
            .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
            .spawn()
            .map_err(|e| format!("cannot launch installer: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = info;
        Err("installing updates is only supported on Windows".to_string())
    }
}

#[cfg(windows)]
fn post_to_tray(hwnd_addr: usize, msg: u32, wparam: usize) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
    let hwnd = HWND(hwnd_addr as *mut std::ffi::c_void);
    let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wparam), LPARAM(0)) };
}

#[cfg(not(windows))]
fn post_to_tray(_hwnd_addr: usize, _msg: u32, _wparam: usize) {}

// ---------------------------------------------------------------------------
// HTTP (WinHTTP: OS-provided TLS, automatic proxy, redirect following)

#[cfg(windows)]
fn http_get(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::Networking::WinHttp::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn err(what: &str) -> String {
        format!("{what} (Win32 error {})", unsafe { GetLastError() }.0)
    }
    /// RAII for a WinHTTP handle (`*mut c_void`); null is a no-op drop.
    struct Handle(*mut std::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    fn parse_https_url(url: &str) -> Option<(String, String)> {
        let rest = url.strip_prefix("https://")?;
        let (host, path) = match rest.split_once('/') {
            Some((h, p)) => (h, format!("/{p}")),
            None => (rest, "/".to_string()),
        };
        if host.is_empty() || host.contains('@') || host.contains(':') {
            return None;
        }
        Some((host.to_string(), path))
    }

    let mut current = url.to_string();
    for _ in 0..=5 {
        let Some((host, path)) = parse_https_url(&current) else {
            return Err(format!("unsupported URL: {url}"));
        };
        let agent = format!("oneshot/{}", current_version_str());
        let session = Handle(unsafe {
            WinHttpOpen(
                PCWSTR(wide(&agent).as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        });
        if session.0.is_null() {
            return Err(err("WinHttpOpen failed"));
        }
        let connect = Handle(unsafe {
            WinHttpConnect(session.0, PCWSTR(wide(&host).as_ptr()), 443, 0)
        });
        if connect.0.is_null() {
            return Err(err("WinHttpConnect failed"));
        }
        let request = Handle(unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(wide("GET").as_ptr()),
                PCWSTR(wide(&path).as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        });
        if request.0.is_null() {
            return Err(err("WinHttpOpenRequest failed"));
        }
        let _ = unsafe { WinHttpSetTimeouts(request.0, 5000, 5000, 5000, 10000) };
        unsafe {
            WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|_| err("WinHttpSendRequest failed"))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| err("WinHttpReceiveResponse failed"))?;
        }
        // Status code.
        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut std::ffi::c_void),
                &mut status_len,
                std::ptr::null_mut(),
            )
            .map_err(|_| err("WinHttpQueryHeaders (status) failed"))?;
        }
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            // QueryHeaders with a null buffer reports the needed size.
            let mut needed: u32 = 0;
            let _ = unsafe {
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_LOCATION,
                    PCWSTR::null(),
                    None,
                    &mut needed,
                    std::ptr::null_mut(),
                )
            };
            if needed == 0 {
                return Err("redirect without a Location header".to_string());
            }
            let mut buf = vec![0u16; (needed as usize / 2) + 1];
            let mut len = (buf.len() * 2) as u32;
            unsafe {
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_LOCATION,
                    PCWSTR::null(),
                    Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
                    &mut len,
                    std::ptr::null_mut(),
                )
                .map_err(|_| err("WinHttpQueryHeaders (location) failed"))?;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            // Handles drop here before the next hop.
            drop(request);
            drop(connect);
            drop(session);
            current = String::from_utf16_lossy(&buf[..end]);
            continue;
        }
        if status != 200 {
            return Err(format!("HTTP {status} from {url}"));
        }
        let mut body: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut read: u32 = 0;
            unsafe {
                WinHttpReadData(
                    request.0,
                    chunk.as_mut_ptr() as *mut std::ffi::c_void,
                    chunk.len() as u32,
                    &mut read,
                )
                .map_err(|_| err("WinHttpReadData failed"))?;
            }
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > max_bytes {
                return Err(format!("response from {url} exceeds {max_bytes} bytes"));
            }
        }
        return Ok(body);
    }
    Err("too many redirects".to_string())
}

// ---------------------------------------------------------------------------
// SHA-256 (small, self-contained; used only to verify downloaded installers)

#[allow(dead_code)]
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bitlen = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parsing() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("v0.2.0-beta"), Some((0, 2, 0)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("v1.2.3.4"), None);
        assert_eq!(parse_version(""), None);
        assert!(is_newer((0, 3, 0), (0, 2, 9)));
        assert!(!is_newer((0, 2, 0), (0, 2, 0)));
    }

    #[test]
    fn manifest_parsing() {
        let sha = "a".repeat(64);
        let text = format!("{{\n  \"version\": \"v0.3.1\",\n  \"sha256\": \"{sha}\"\n}}");
        let info = parse_manifest(&text).expect("valid manifest");
        assert_eq!(info.version, (0, 3, 1));
        assert_eq!(info.version_str, "0.3.1");
        assert_eq!(info.sha256, sha);
        assert!(parse_manifest("{\"version\": \"0.3.1\"}").is_none());
        assert!(parse_manifest("{\"version\": \"0.3.1\", \"sha256\": \"zz\"}").is_none());
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
