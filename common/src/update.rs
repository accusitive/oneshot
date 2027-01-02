//! Shared self-update support: manifest parsing, GitHub release checks
//! (WinHTTP on Windows), installer download/verification/launch, and the
//! daily-check timestamp shared by the daemon and the settings window.
//!
//! The daemon layers its tray-message state on top of this; the
//! configurator calls it directly from a worker thread. Neither keeps
//! its own copy of the URLs, version parsing, or checksum check.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MANIFEST_URL: &str =
    "https://github.com/accusitive/oneshot/releases/latest/download/latest.json";
pub const SETUP_URL: &str =
    "https://github.com/accusitive/oneshot/releases/latest/download/oneshot-setup.exe";

const CHECK_INTERVAL_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: (u32, u32, u32),
    pub version_str: String,
    pub sha256: String,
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

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn last_check_path() -> PathBuf {
    crate::config_dir().join("update-check.txt")
}

/// True when the daily background check is due (no timestamp yet, or
/// the last one is at least a day old).
pub fn check_due() -> bool {
    let Ok(text) = std::fs::read_to_string(last_check_path()) else { return true };
    match text.trim().parse::<u64>() {
        Ok(last) => unix_now().saturating_sub(last) >= CHECK_INTERVAL_SECS,
        Err(_) => true,
    }
}

/// Record that a check just ran, throttling the next background one.
pub fn record_check() {
    let path = last_check_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, unix_now().to_string());
}

/// Download the installer for `info` to a temp file, verify its SHA-256
/// against the manifest, and launch it. The Inno Setup installer closes
/// the running daemon/configurator itself (`PrepareToInstall`).
pub fn download_and_install(info: &UpdateInfo) -> Result<(), String> {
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

// ---------------------------------------------------------------------------
// HTTP (WinHTTP: OS-provided TLS, automatic proxy, redirect following)

#[cfg(windows)]
fn http_get(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::Networking::WinHttp::*;

    use crate::wide;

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
            WinHttpSendRequest(request.0, None, None, 0, 0, 0)
                .map_err(|_| err("WinHttpSendRequest failed"))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|_| err("WinHttpReceiveResponse failed"))?;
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
    for block in msg.as_chunks::<64>().0 {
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
