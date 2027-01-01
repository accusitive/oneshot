//! The persisted-configuration layer for the settings window: reads
//! and writes the per-user `config.ini` (`%LOCALAPPDATA%\oneshot\` on
//! Windows, `$XDG_CONFIG_HOME/oneshot/` or `~/.config/oneshot/` on
//! Linux), a flat `key = value` text format (with `#` comments). The
//! daemon (`oneshot::config`) parses the same file for its own
//! settings; this module additionally owns the editor-only concerns:
//! built-in defaults layered under the file, verbatim preservation of
//! unknown keys across a save, autostart, and the daemon-reload ping.

use std::path::{Path, PathBuf};

/// Liquid-glass appearance of this window. The defaults are the
/// preferred look; the values live in the config file and are edited
/// from the "Liquid glass" section of the settings panel. (On Linux
/// there is no desktop-duplication backdrop to refract; the sliders
/// still persist and tint the flat panel.)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassStyle {
    pub blur_radius_px: f32,
    pub refraction_px: f32,
    pub dispersion: f32,
    pub tint_alpha: f32,
}

impl Default for GlassStyle {
    fn default() -> Self {
        GlassStyle {
            blur_radius_px: 25.0,
            refraction_px: 8.0,
            dispersion: 0.63,
            tint_alpha: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub hotkeys: Vec<String>, // spec strings, e.g. "ctrl+alt+shift+s"
    pub save_dir: String,     // initial Ctrl+S dialog directory
    pub autostart: bool,      // Run key (Win) / systemd --user (Linux)
    pub check_updates: bool,  // daily background update check
    pub glass: GlassStyle,
    // Keys this build doesn't understand, preserved verbatim across a
    // save so hand-edits and future settings survive the editor.
    pub extra: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkeys: Vec::new(),
            save_dir: String::new(),
            autostart: false,
            check_updates: true,
            glass: GlassStyle::default(),
            extra: Vec::new(),
        }
    }
}

fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii_whitespace())
}

fn parse_bool(value: &str) -> Option<bool> {
    match trim(value).to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// `strtof`-flavoured parse: the longest valid numeric prefix wins
/// ("25px" parses as 25, as it did under the C++ editor).
fn parse_clamped_float(value: &str, lo: f32, hi: f32) -> Option<f32> {
    let v = trim(value);
    let lower = v.to_ascii_lowercase();
    let prefix_len = if lower.starts_with("infinity") {
        8
    } else if lower.starts_with("inf") || lower.starts_with("nan") {
        3
    } else {
        let mut end = 0;
        let bytes = v.as_bytes();
        // optional sign
        if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
            end += 1;
        }
        let mut seen_digit = false;
        let mut seen_dot = false;
        while end < bytes.len() {
            match bytes[end] {
                b'0'..=b'9' => {
                    seen_digit = true;
                    end += 1;
                }
                b'.' if !seen_dot => {
                    seen_dot = true;
                    end += 1;
                }
                b'e' | b'E' if seen_digit => {
                    end += 1;
                    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
                        end += 1;
                    }
                    let exp_start = end;
                    while end < bytes.len() && bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                    if end == exp_start {
                        end -= 1; // dangling exponent marker is not part of the number
                        if bytes[end] == b'+' || bytes[end] == b'-' {
                            end -= 1;
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        if !seen_digit {
            return None;
        }
        end
    };
    let parsed: f32 = v[..prefix_len].parse().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    Some(parsed.clamp(lo, hi))
}

fn format_float(v: f32) -> String {
    // Mirrors the C++ "%.3f, then strip trailing zeros and dot".
    let mut s = format!("{v:.3}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s.is_empty() {
        "0".to_string()
    } else {
        s
    }
}

fn get_env(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => None,
    }
}

/// Directory holding `config.ini`: `%LOCALAPPDATA%\oneshot` (Windows),
/// `$XDG_CONFIG_HOME/oneshot` or `~/.config/oneshot` (Linux).
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    let base = match get_env("LOCALAPPDATA") {
        Some(local) => PathBuf::from(local),
        None => match get_env("USERPROFILE") {
            Some(profile) => PathBuf::from(profile).join("AppData").join("Local"),
            None => PathBuf::from("."),
        },
    };
    #[cfg(not(windows))]
    let base = match get_env("XDG_CONFIG_HOME") {
        Some(xdg) => PathBuf::from(xdg),
        None => match get_env("HOME") {
            Some(home) => PathBuf::from(home).join(".config"),
            None => PathBuf::from(".config"),
        },
    };
    base.join("oneshot")
}

/// Default Ctrl+S directory: `~/Pictures/Screenshots` (empty when the
/// home directory env var is unset).
pub fn default_save_dir() -> String {
    #[cfg(windows)]
    let home = get_env("USERPROFILE");
    #[cfg(not(windows))]
    let home = get_env("HOME");
    match home {
        Some(h) => PathBuf::from(h)
            .join("Pictures")
            .join("Screenshots")
            .to_string_lossy()
            .into_owned(),
        None => String::new(),
    }
}

/// Load settings with file values layered over built-in defaults
/// (default hotkeys, Pictures\Screenshots, update checks on,
/// autostart from the current platform state). A missing file is not
/// an error.
pub fn load_settings(dir: &Path) -> Settings {
    let mut s = Settings {
        hotkeys: vec![
            "printscreen".to_string(),
            "ctrl+alt+shift+s".to_string(),
        ],
        save_dir: default_save_dir(),
        autostart: read_autostart(),
        check_updates: true,
        glass: GlassStyle::default(),
        extra: Vec::new(),
    };

    let text = match std::fs::read(dir.join("config.ini")) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => return s,
    };

    let mut file_hotkeys = false;
    for line in text.lines() {
        let trimmed = trim(line);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(eq) = trimmed.find('=') else {
            continue; // daemon warns; editor ignores
        };
        let key = trim(&trimmed[..eq]).to_ascii_lowercase();
        let value = trim(&trimmed[eq + 1..]);
        match key.as_str() {
            "hotkey" => {
                if !file_hotkeys {
                    s.hotkeys.clear();
                    file_hotkeys = true;
                }
                if s.hotkeys.len() < 8 {
                    s.hotkeys.push(value.to_string());
                }
            }
            "save_dir" => s.save_dir = value.to_string(),
            "autostart" => {
                if let Some(b) = parse_bool(value) {
                    s.autostart = b;
                }
            }
            "check_updates" => {
                if let Some(b) = parse_bool(value) {
                    s.check_updates = b;
                }
            }
            "glass.blur_radius_px" => {
                if let Some(v) = parse_clamped_float(value, 0.0, 64.0) {
                    s.glass.blur_radius_px = v;
                }
            }
            "glass.refraction_px" => {
                if let Some(v) = parse_clamped_float(value, 0.0, 40.0) {
                    s.glass.refraction_px = v;
                }
            }
            "glass.dispersion" => {
                if let Some(v) = parse_clamped_float(value, 0.0, 2.0) {
                    s.glass.dispersion = v;
                }
            }
            "glass.tint_alpha" => {
                if let Some(v) = parse_clamped_float(value, 0.0, 0.5) {
                    s.glass.tint_alpha = v;
                }
            }
            // Recognized glass keys with unparsable values fall into
            // the arms above and are ignored like the daemon's, rather
            // than preserved as unknown keys.
            _ => s.extra.push((key, value.to_string())),
        }
    }
    s
}

/// Write all settings (plus preserved unknown keys) atomically:
/// `config.ini.tmp`, then a replacing rename over `config.ini`.
pub fn save_settings(dir: &Path, s: &Settings) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let mut out = String::from("# oneshot settings (edited by oneshot-config)\n");
    for hk in &s.hotkeys {
        let hk = trim(hk);
        if !hk.is_empty() {
            out.push_str(&format!("hotkey = {hk}\n"));
        }
    }
    let save_dir = trim(&s.save_dir);
    if !save_dir.is_empty() {
        out.push_str(&format!("save_dir = {save_dir}\n"));
    }
    out.push_str(&format!(
        "check_updates = {}\n",
        if s.check_updates { "true" } else { "false" }
    ));
    out.push_str(&format!(
        "autostart = {}\n",
        if s.autostart { "true" } else { "false" }
    ));
    out.push_str(&format!(
        "glass.blur_radius_px = {}\n",
        format_float(s.glass.blur_radius_px)
    ));
    out.push_str(&format!(
        "glass.refraction_px = {}\n",
        format_float(s.glass.refraction_px)
    ));
    out.push_str(&format!(
        "glass.dispersion = {}\n",
        format_float(s.glass.dispersion)
    ));
    out.push_str(&format!(
        "glass.tint_alpha = {}\n",
        format_float(s.glass.tint_alpha)
    ));
    for (key, value) in &s.extra {
        out.push_str(&format!("{key} = {value}\n"));
    }

    let tmp_path = dir.join("config.ini.tmp");
    let final_path = dir.join("config.ini");
    if std::fs::write(&tmp_path, &out).is_err() {
        return false;
    }
    std::fs::rename(&tmp_path, &final_path).is_ok()
}

/// Full save path used by the UI's Save button: persist the file,
/// apply the autostart setting, then tell a running daemon to reload.
pub fn apply_and_persist(settings: &Settings, dir: &Path) -> Result<(), String> {
    if !save_settings(dir, settings) {
        return Err(format!(
            "Couldn't write {}.",
            dir.join("config.ini").display()
        ));
    }
    apply_autostart(settings.autostart)?;
    post_reload_to_daemon();
    Ok(())
}

/// Validate a hotkey spec with the same rules as the daemon's `--key`
/// parser. `Ok(())` when valid, else a short reason.
pub fn validate_hotkey_spec(spec_in: &str) -> Result<(), String> {
    let spec = trim(spec_in);
    if spec.is_empty() {
        return Err("empty".to_string());
    }
    let parts: Vec<&str> = spec.split('+').map(trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err("empty component".to_string());
    }
    for m in &parts[..parts.len() - 1] {
        let m_lower = m.to_ascii_lowercase();
        if !matches!(
            m_lower.as_str(),
            "ctrl" | "control" | "alt" | "shift" | "super" | "win" | "meta" | "cmd"
        ) {
            return Err(format!("unknown modifier \"{m}\""));
        }
    }
    let last = parts[parts.len() - 1];
    let k = last.to_ascii_lowercase();
    if k.len() == 1 {
        let c = k.as_bytes()[0];
        return if c.is_ascii_alphanumeric() {
            Ok(())
        } else {
            Err(format!("unsupported key \"{last}\""))
        };
    }
    if k.starts_with('f') {
        // Mirror the daemon: f<digits> in 1..24, anything else starting
        // with f is an error rather than falling through to named keys.
        let digits = k.len() > 1 && k[1..].bytes().all(|b| b.is_ascii_digit());
        if digits {
            return match k[1..].parse::<i64>() {
                Ok(n) if (1..=24).contains(&n) => Ok(()),
                _ => Err("unsupported function key (use f1-f24)".to_string()),
            };
        }
        return Err(format!(
            "unsupported function key \"{last}\" (use f1-f24)"
        ));
    }
    const NAMED: [&str; 11] = [
        "print", "printscreen", "prtsc", "prtscr", "snapshot", "insert", "ins", "delete",
        "del", "home", "end",
    ];
    if NAMED.contains(&k.as_str()) {
        Ok(())
    } else {
        Err(format!("unknown key \"{last}\""))
    }
}

// ---------------------------------------------------------------------------
// Autostart + daemon reload (platform-specific)

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn read_autostart() -> bool {
    use windows::Win32::System::Registry::*;
    use windows::core::PCWSTR;

    let run_subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let run_value = wide("oneshot");

    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(run_subkey.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        )
        .0
            != 0
        {
            return false;
        }
        let mut buf = [0u16; 64];
        let mut size = (buf.len() * 2) as u32;
        let found = RegQueryValueExW(
            key,
            PCWSTR(run_value.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size as *mut u32),
        )
        .0
            == 0;
        let _ = RegCloseKey(key);
        found
    }
}

#[cfg(windows)]
fn sibling_exe_path(exe_name: &str) -> PathBuf {
    match std::env::current_exe() {
        Ok(exe) => match exe.parent() {
            Some(dir) => dir.join(exe_name),
            None => PathBuf::from(exe_name),
        },
        Err(_) => PathBuf::from(exe_name),
    }
}

#[cfg(windows)]
pub fn apply_autostart(on: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::*;
    use windows::core::PCWSTR;

    let run_subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let run_value = wide("oneshot");

    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(run_subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .0
            != 0
        {
            return Err("Couldn't open the autostart setting.".to_string());
        }
        let result = if on {
            let value = format!("\"{}\"", sibling_exe_path("oneshot.exe").display());
            let wide_value = wide(&value);
            let bytes = std::slice::from_raw_parts(
                wide_value.as_ptr() as *const u8,
                wide_value.len() * 2,
            );
            if RegSetValueExW(key, PCWSTR(run_value.as_ptr()), None, REG_SZ, Some(bytes)).0 == 0 {
                Ok(())
            } else {
                Err("Couldn't write the autostart setting.".to_string())
            }
        } else {
            let st = RegDeleteValueW(key, PCWSTR(run_value.as_ptr()));
            // ERROR_SUCCESS, or ERROR_FILE_NOT_FOUND (value absent).
            if st.0 == 0 || st.0 == 2 {
                Ok(())
            } else {
                Err("Couldn't remove the autostart setting.".to_string())
            }
        };
        let _ = RegCloseKey(key);
        result
    }
}

#[cfg(windows)]
pub fn post_reload_to_daemon() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;
    // Must match WM_RELOAD_CONFIG in the daemon's windows backend.
    const WM_RELOAD_CONFIG: u32 = WM_USER + 101;
    unsafe {
        if let Ok(tray) = FindWindowW(w!("OneShot.Tray"), None) {
            let _ = PostMessageW(Some(tray), WM_RELOAD_CONFIG, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(target_os = "linux")]
fn systemd_user_dir() -> PathBuf {
    // ~/.config/systemd/user (honoring XDG_CONFIG_HOME), where
    // `systemctl --user enable` puts its wants/ symlinks.
    if let Some(xdg) = get_env("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("systemd").join("user");
    }
    if let Some(home) = get_env("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("systemd")
            .join("user");
    }
    PathBuf::from(".config").join("systemd").join("user")
}

#[cfg(target_os = "linux")]
fn run_systemctl_user(verb: &str) -> bool {
    use std::process::{Command, Stdio};
    Command::new("systemctl")
        .args(["--user", verb, "oneshot.service"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|st| st.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
pub fn read_autostart() -> bool {
    let link = systemd_user_dir()
        .join("default.target.wants")
        .join("oneshot.service");
    // Symlink (even a dangling one) or plain file both count.
    link.symlink_metadata().is_ok()
}

#[cfg(target_os = "linux")]
pub fn apply_autostart(on: bool) -> Result<(), String> {
    if run_systemctl_user(if on { "enable" } else { "disable" }) {
        return Ok(());
    }
    Err(if on {
        "Couldn't enable the oneshot systemd user service \
         (is oneshot.service installed? see packaging/arch)."
            .to_string()
    } else {
        "Couldn't disable the oneshot systemd user service.".to_string()
    })
}

#[cfg(target_os = "linux")]
pub fn post_reload_to_daemon() {
    // The Linux daemon reloads config.ini on SIGUSR1. Find oneshot
    // processes owned by us in /proc and signal them; no pidfile
    // exists to read instead.
    use std::os::unix::fs::MetadataExt;
    let me = unsafe { libc::geteuid() };
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        return;
    };
    for entry in proc_dir.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let pid_dir = entry.path();
        let Ok(comm) = std::fs::read_to_string(pid_dir.join("comm")) else {
            continue;
        };
        if comm.trim() != "oneshot" {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&pid_dir) else {
            continue;
        };
        if meta.uid() != me {
            continue;
        }
        if let Ok(pid) = name.parse::<libc::pid_t>() {
            unsafe {
                libc::kill(pid, libc::SIGUSR1);
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn read_autostart() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn apply_autostart(_on: bool) -> Result<(), String> {
    Err("Autostart is not supported on this platform.".to_string())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn post_reload_to_daemon() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_accepts_documented_specs() {
        for spec in [
            "printscreen",
            "ctrl+alt+shift+s",
            "f9",
            "F24",
            "super+shift+s",
            "a",
            "0",
            "ctrl+delete",
            "alt+home",
            "PrtScr",
            "ctrl + alt + shift + s",
        ] {
            assert!(validate_hotkey_spec(spec).is_ok(), "{spec}");
        }
    }

    #[test]
    fn validate_rejects_with_documented_reasons() {
        assert_eq!(validate_hotkey_spec("").unwrap_err(), "empty");
        assert_eq!(validate_hotkey_spec("ctrl++s").unwrap_err(), "empty component");
        assert_eq!(
            validate_hotkey_spec("banana+s").unwrap_err(),
            "unknown modifier \"banana\""
        );
        assert_eq!(
            validate_hotkey_spec("ctrl+!").unwrap_err(),
            "unsupported key \"!\""
        );
        assert_eq!(
            validate_hotkey_spec("f25").unwrap_err(),
            "unsupported function key (use f1-f24)"
        );
        assert_eq!(
            validate_hotkey_spec("florp").unwrap_err(),
            "unsupported function key \"florp\" (use f1-f24)"
        );
        assert_eq!(
            validate_hotkey_spec("ctrl+banana").unwrap_err(),
            "unknown key \"banana\""
        );
    }

    #[test]
    fn float_formatting_and_prefix_parsing() {
        assert_eq!(format_float(25.0), "25");
        assert_eq!(format_float(0.63), "0.63");
        assert_eq!(format_float(0.0), "0");
        assert_eq!(format_float(8.5), "8.5");
        assert_eq!(parse_clamped_float("25px", 0.0, 64.0), Some(25.0));
        assert_eq!(parse_clamped_float("999", 0.0, 64.0), Some(64.0));
        assert_eq!(parse_clamped_float("-1", 0.0, 0.5), Some(0.0));
        assert_eq!(parse_clamped_float("banana", 0.0, 64.0), None);
        assert_eq!(parse_clamped_float("inf", 0.0, 64.0), None);
        assert_eq!(parse_clamped_float("1e2", 0.0, 64.0), Some(64.0));
    }

    #[test]
    fn save_load_roundtrip_preserves_unknown_keys() {
        let dir = std::env::temp_dir().join(format!(
            "oneshot-config-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let settings = Settings {
            hotkeys: vec!["f9".to_string(), "ctrl+alt+shift+s".to_string()],
            save_dir: r"D:\Shots".to_string(),
            autostart: true,
            check_updates: false,
            glass: GlassStyle {
                blur_radius_px: 40.0,
                refraction_px: 12.5,
                dispersion: 0.5,
                tint_alpha: 0.25,
            },
            extra: vec![("future_key".to_string(), "whatever".to_string())],
        };
        assert!(save_settings(&dir, &settings));
        let text = std::fs::read_to_string(dir.join("config.ini")).unwrap();
        assert!(text.starts_with("# oneshot settings (edited by oneshot-config)\n"));
        assert!(text.contains("hotkey = f9\n"));
        assert!(text.contains("glass.dispersion = 0.5\n"));
        assert!(text.contains("future_key = whatever\n"));

        let loaded = load_settings(&dir);
        assert_eq!(loaded.hotkeys, settings.hotkeys);
        assert_eq!(loaded.save_dir, settings.save_dir);
        assert_eq!(loaded.check_updates, false);
        assert_eq!(loaded.glass, settings.glass);
        assert_eq!(loaded.extra, settings.extra);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_file_is_defaults() {
        let dir = std::env::temp_dir().join("oneshot-config-test-nonexistent-xyz");
        let loaded = load_settings(&dir);
        assert_eq!(loaded.hotkeys, vec!["printscreen", "ctrl+alt+shift+s"]);
        assert!(loaded.check_updates);
        assert_eq!(loaded.glass, GlassStyle::default());
    }
}
