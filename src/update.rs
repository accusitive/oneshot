//! Daemon-side driver for the shared updater (`oneshot_common::update`):
//! once a day (or on demand from the tray menu / `--check-update`) fetch
//! `latest.json` from the GitHub release, and if it is newer, offer to
//! download `oneshot-setup.exe`, verify its SHA-256 against the manifest,
//! and run it.
//!
//! Updates are fetched on a short-lived thread; the check/install
//! outcome is reported back to the single-threaded tray message loop via
//! the WM_ONESHOT_* messages below (the thread never touches tray state
//! directly). The actual manifest/HTTP/checksum logic lives in
//! `oneshot_common` so the settings window can run the same update flow.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use oneshot_common::update;

pub use oneshot_common::update::{current_version_str, UpdateInfo};

// Posted to the tray window by worker threads. WPARAM carries `force`
// (1 = user asked explicitly, so "already up to date" is worth a balloon;
// 0 = background check, stay silent unless an update exists).
pub const WM_ONESHOT_UPDATE_AVAILABLE: u32 = 0x0400 + 201;
pub const WM_ONESHOT_UPDATE_NONE: u32 = 0x0400 + 202;
pub const WM_ONESHOT_UPDATE_ERROR: u32 = 0x0400 + 203;
pub const WM_ONESHOT_DOWNLOAD_STARTED: u32 = 0x0400 + 204;
pub const WM_ONESHOT_DOWNLOAD_FAILED: u32 = 0x0400 + 205;

const WM_CLOSE: u32 = 0x0010;

static PENDING: Mutex<Option<UpdateInfo>> = Mutex::new(None);
static STATUS: Mutex<Option<String>> = Mutex::new(None);
static CHECKING: AtomicBool = AtomicBool::new(false);
static DOWNLOADING: AtomicBool = AtomicBool::new(false);

/// Poison-tolerant lock: a panicked holder shouldn't wedge updates.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn take_pending() -> Option<UpdateInfo> {
    lock(&PENDING).take()
}

pub fn take_status() -> Option<String> {
    lock(&STATUS).take()
}

/// `--check-update` entry point (see main.rs).
pub fn cli_check() -> i32 {
    match update::check() {
        Ok(Some(info)) => {
            println!(
                "Update available: oneshot {} (you have {})\n\
                 Right-click the oneshot tray icon and choose Update, open the configurator,\n\
                 or download it from:\n{}",
                info.version_str,
                current_version_str(),
                update::SETUP_URL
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

/// Spawn a background check. `hwnd_addr` is the tray window's HWND as
/// usize (the raw handle is not Send). No-op if a check is already running
/// or (when `force` is false) the last check was less than a day ago.
pub fn spawn_check(hwnd_addr: usize, force: bool) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let result = if !force && !update::check_due() {
            None // throttled: post nothing at all
        } else {
            update::record_check();
            match update::check() {
                Ok(Some(info)) => {
                    *lock(&PENDING) = Some(info);
                    Some(WM_ONESHOT_UPDATE_AVAILABLE)
                }
                Ok(None) => Some(WM_ONESHOT_UPDATE_NONE),
                Err(e) => {
                    *lock(&STATUS) = Some(e);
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
        match update::download_and_install(&info) {
            Ok(()) => post_to_tray(hwnd_addr, WM_CLOSE, 0),
            Err(e) => {
                *lock(&STATUS) = Some(e);
                post_to_tray(hwnd_addr, WM_ONESHOT_DOWNLOAD_FAILED, 0);
            }
        }
        DOWNLOADING.store(false, Ordering::SeqCst);
    });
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
