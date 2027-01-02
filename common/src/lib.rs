//! Code shared by the `oneshot` daemon and the `oneshot-config`
//! settings window. Currently the single owner of the `config.ini`
//! syntax:
//! hotkey specs, the flat `key = value` persisted-config parser
//! (including the editor-owned `glass.*` appearance values and their
//! ranges), and where the config file lives. Neither program keeps
//! its own copy of any of this; the editor only layers its defaults
//! and UI state over [`PersistedConfig`] and owns *writing* the file.
//!
//! Deliberately a flat `key = value` text format with `#` comments —
//! no sections, no quoting — so both programs can read/write it
//! without a TOML dependency anywhere. Unknown keys are collected in
//! [`PersistedConfig::extra`] so the editor can preserve them
//! verbatim across a save; the daemon ignores them.

use std::path::PathBuf;

pub mod update;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Char(u8), // ASCII, uppercase for letters
    F(u8),    // 1..=24
    PrintScreen,
    Insert,
    Delete,
    Home,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub key: Key,
}

impl Hotkey {
    pub fn new(key: Key) -> Self {
        Hotkey { ctrl: false, alt: false, shift: false, super_key: false, key }
    }

    /// Canonical `--key` / `hotkey =` spec string, e.g.
    /// `ctrl+alt+shift+s`. The config editor edits hotkeys as strings,
    /// so it round-trips through this instead of keeping a second
    /// formatter/parser pair in sync with [`parse_hotkey`].
    pub fn to_spec_string(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("ctrl".to_string());
        }
        if self.alt {
            parts.push("alt".to_string());
        }
        if self.shift {
            parts.push("shift".to_string());
        }
        if self.super_key {
            parts.push("super".to_string());
        }
        parts.push(match self.key {
            Key::Char(b) => (b as char).to_ascii_lowercase().to_string(),
            Key::F(n) => format!("f{n}"),
            Key::PrintScreen => "printscreen".to_string(),
            Key::Insert => "insert".to_string(),
            Key::Delete => "delete".to_string(),
            Key::Home => "home".to_string(),
            Key::End => "end".to_string(),
        });
        parts.join("+")
    }
}

/// The built-in hotkey bindings (the daemon's `--key` default and the
/// editor's initial rows): PrintScreen and Ctrl+Alt+Shift+S.
pub fn default_hotkeys() -> Vec<Hotkey> {
    vec![
        Hotkey::new(Key::PrintScreen),
        Hotkey {
            ctrl: true,
            alt: true,
            shift: true,
            super_key: false,
            key: Key::Char(b'S'),
        },
    ]
}

pub fn parse_hotkey(spec: &str) -> Result<Hotkey, String> {
    let mut hk = Hotkey::new(Key::Char(b'S'));
    let parts: Vec<&str> = spec.split('+').collect();
    if parts.is_empty() || parts.iter().any(|p| p.trim().is_empty()) {
        return Err("empty component".to_string());
    }
    let (mods, key_part) = parts.split_at(parts.len() - 1);
    for m in mods {
        match m.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => hk.ctrl = true,
            "alt" => hk.alt = true,
            "shift" => hk.shift = true,
            "super" | "win" | "meta" | "cmd" => hk.super_key = true,
            other => return Err(format!("unknown modifier {other:?}")),
        }
    }
    let k = key_part[0].trim().to_ascii_lowercase();
    if k.len() == 1 {
        let b = k.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            hk.key = Key::Char(b.to_ascii_uppercase());
            return Ok(hk);
        }
        return Err(format!("unsupported key {k:?}"));
    }
    if k.starts_with('f') {
        if let Ok(n) = k[1..].parse::<u8>() {
            if (1..=24).contains(&n) {
                hk.key = Key::F(n);
                return Ok(hk);
            }
        }
        return Err(format!("unsupported function key {k:?} (use f1-f24)"));
    }
    hk.key = match k.as_str() {
        "print" | "printscreen" | "prtsc" | "prtscr" | "snapshot" => Key::PrintScreen,
        "insert" | "ins" => Key::Insert,
        "delete" | "del" => Key::Delete,
        "home" => Key::Home,
        "end" => Key::End,
        other => return Err(format!("unknown key {other:?}")),
    };
    Ok(hk)
}

// ---------------------------------------------------------------------------
// Persisted configuration (the file the Configure… dialog writes).
//
// Keys:
//   hotkey = <spec>            repeatable, same syntax as --key
//   save_dir = <path>          initial directory of the Ctrl+S dialog
//   check_updates = <bool>     daily background update check (Windows)
//   autostart = <bool>         editor-owned (Windows Run key); daemon ignores
//   glass.blur_radius_px = <f> editor-owned appearance, daemon ignores
//   glass.refraction_px = <f>  editor-owned appearance, daemon ignores
//   glass.dispersion = <f>     editor-owned appearance, daemon ignores
//   glass.tint_alpha = <f>     editor-owned appearance, daemon ignores

/// Liquid-glass appearance of the config editor window. Parsed (and
/// range-clamped) here so the file has one owner of both the ranges
/// and the value syntax; the daemon itself never renders glass.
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

impl GlassStyle {
    /// Accepted `(min, max)` per field: the file parser clamps to
    /// these and the editor's sliders must not offer wider values.
    pub const BLUR_RADIUS_PX_RANGE: (f32, f32) = (0.0, 64.0);
    pub const REFRACTION_PX_RANGE: (f32, f32) = (0.0, 40.0);
    pub const DISPERSION_RANGE: (f32, f32) = (0.0, 2.0);
    pub const TINT_ALPHA_RANGE: (f32, f32) = (0.0, 0.5);
}

/// What's actually in the config file. `None` fields mean "not set in
/// the file" (fall back to built-in defaults), as opposed to an
/// explicit value. `autostart`/`glass`/`extra` are recorded for the
/// editor and ignored by the daemon beyond validation.
#[derive(Debug, Clone)]
#[allow(dead_code)] // autostart/glass/extra: editor-owned, daemon never reads them
pub struct PersistedConfig {
    pub hotkeys: Option<Vec<Hotkey>>,
    pub save_dir: Option<PathBuf>,
    pub autostart: Option<bool>,
    pub check_updates: Option<bool>,
    pub glass: GlassStyle,
    /// Keys this build doesn't understand, in file order. The daemon
    /// ignores them; the editor writes them back verbatim on save so
    /// hand-edits and future settings survive the editor.
    pub extra: Vec<(String, String)>,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        PersistedConfig {
            hotkeys: None,
            save_dir: None,
            autostart: None,
            check_updates: None,
            glass: GlassStyle::default(),
            extra: Vec::new(),
        }
    }
}

/// Non-empty environment variable, or `None` when unset/empty.
pub fn env_nonempty(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => None,
    }
}

/// NUL-terminated UTF-16 encoding, for Win32 `*W` APIs.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Default Ctrl+S directory: `~/Pictures/Screenshots`, or `None`
/// when the home-directory env var (`USERPROFILE` on Windows,
/// `HOME` elsewhere) is unset/empty. Callers layer their own
/// fallback (current directory, empty string).
pub fn default_save_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = env_nonempty("USERPROFILE");
    #[cfg(not(windows))]
    let home = env_nonempty("HOME");
    home.map(|h| PathBuf::from(h).join("Pictures").join("Screenshots"))
}

/// Posted by `oneshot-config` to the daemon's tray window after it
/// saves the config file, asking it to re-read the file. (`WM_USER`
/// is `0x0400`; both Windows programs must agree on this value.)
pub const WM_RELOAD_CONFIG: u32 = 0x0400 + 101;

/// Days-since-epoch -> civil date breakdown (Howard Hinnant's
/// algorithm), UTC, for an epoch-seconds timestamp.
pub fn utc_breakdown(epoch_secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = epoch_secs.div_euclid(86_400);
    let tod = epoch_secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0,399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0,365]
    let mp = (5 * doy + 2) / 153; // [0,11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1,31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1,12]
    let year = if m <= 2 { y + 1 } else { y } as i32;
    (
        year,
        m as u32,
        d as u32,
        (tod / 3600) as u32,
        ((tod % 3600) / 60) as u32,
        (tod % 60) as u32,
    )
}

/// Saved-screenshot filename for a broken-down local time, e.g.
/// `oneshot-20261224-203033.png` (the daemon's naming scheme; the
/// editor's recent-screenshots captions parse the same layout).
pub fn format_screenshot_name(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> String {
    format!("oneshot-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}.png")
}

/// Inverse of [`format_screenshot_name`] for captions:
/// `"oneshot-20261224-203033.png"` -> `"2026-12-24 20:30:33"`.
/// `None` for any other filename.
pub fn screenshot_timestamp_from_name(filename: &str) -> Option<String> {
    let prefix = "oneshot-";
    if filename.starts_with(prefix)
        && filename.len() == prefix.len() + 15 + 4
        && filename.ends_with(".png")
    {
        let s = &filename[prefix.len()..prefix.len() + 15];
        return Some(format!(
            "{}-{}-{} {}:{}:{}",
            &s[0..4],
            &s[4..6],
            &s[6..8],
            &s[9..11],
            &s[11..13],
            &s[13..15]
        ));
    }
    None
}

/// Directory holding `config.ini`: `%LOCALAPPDATA%\oneshot` on Windows
/// (next to the updater's `update-check.txt`; falling back to
/// `%USERPROFILE%\AppData\Local`, then `./oneshot`),
/// `$XDG_CONFIG_HOME/oneshot` or `~/.config/oneshot` on Linux
/// (falling back to `./.config/oneshot`). One definition shared by
/// daemon and editor so they can never disagree on (or write to a
/// file the other doesn't read).
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    let base = match env_nonempty("LOCALAPPDATA") {
        Some(local) => PathBuf::from(local),
        None => match env_nonempty("USERPROFILE") {
            Some(profile) => PathBuf::from(profile).join("AppData").join("Local"),
            None => PathBuf::from("."),
        },
    };
    #[cfg(not(windows))]
    let base = match env_nonempty("XDG_CONFIG_HOME") {
        Some(xdg) => PathBuf::from(xdg),
        None => match env_nonempty("HOME") {
            Some(home) => PathBuf::from(home).join(".config"),
            None => PathBuf::from(".config"),
        },
    };
    base.join("oneshot")
}

/// File name of the persisted configuration inside [`config_dir`].
pub const CONFIG_FILE_NAME: &str = "config.ini";

/// Where the config file lives: `config_dir()/config.ini`.
pub fn config_file_path() -> PathBuf {
    config_dir().join(CONFIG_FILE_NAME)
}

/// Read the persisted config from [`config_file_path`], or defaults
/// when there is no file (the normal first-run state). Invalid lines
/// are reported on stderr and skipped; one bad line never stops the
/// daemon from starting.
pub fn load_persisted() -> PersistedConfig {
    let path = config_file_path();
    let Ok(bytes) = std::fs::read(&path) else {
        return PersistedConfig::default();
    };
    let text = String::from_utf8_lossy(&bytes);
    let (cfg, warnings) = parse_config_text(&text);
    for w in warnings {
        eprintln!("oneshot: {w} (in {})", path.display());
    }
    cfg
}

const MAX_FILE_HOTKEYS: usize = 8;

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// `strtof`-flavoured parse: the longest valid numeric prefix wins
/// ("25px" parses as 25, as it did under the C++ editor), clamped to
/// `[lo, hi]`. `None` for non-numeric or non-finite (`inf`/`nan`)
/// values. This is the one syntax both programs accept for the
/// `glass.*` keys.
fn parse_clamped_float(value: &str, lo: f32, hi: f32) -> Option<f32> {
    let v = value.trim();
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

fn parse_glass_field(
    style: &mut GlassStyle,
    key: &str,
    value: &str,
    warnings: &mut Vec<String>,
) {
    let (slot, lo, hi): (&mut f32, f32, f32) = match key {
        "glass.blur_radius_px" => (
            &mut style.blur_radius_px,
            GlassStyle::BLUR_RADIUS_PX_RANGE.0,
            GlassStyle::BLUR_RADIUS_PX_RANGE.1,
        ),
        "glass.refraction_px" => (
            &mut style.refraction_px,
            GlassStyle::REFRACTION_PX_RANGE.0,
            GlassStyle::REFRACTION_PX_RANGE.1,
        ),
        "glass.dispersion" => (
            &mut style.dispersion,
            GlassStyle::DISPERSION_RANGE.0,
            GlassStyle::DISPERSION_RANGE.1,
        ),
        "glass.tint_alpha" => (
            &mut style.tint_alpha,
            GlassStyle::TINT_ALPHA_RANGE.0,
            GlassStyle::TINT_ALPHA_RANGE.1,
        ),
        _ => return,
    };
    match parse_clamped_float(value, lo, hi) {
        Some(v) => *slot = v,
        None => warnings.push(format!("ignoring invalid value {value:?} for {key}")),
    }
}

/// Parse config-file text. Returns the settings plus one warning per
/// skipped line. Lines are `key = value`; `#` starts a full-line
/// comment (values are taken verbatim so paths may contain `#`).
pub fn parse_config_text(text: &str) -> (PersistedConfig, Vec<String>) {
    let mut cfg = PersistedConfig::default();
    let mut warnings = Vec::new();
    let mut hotkeys: Vec<Hotkey> = Vec::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            warnings.push(format!("ignoring malformed line {}: {line:?}", lineno + 1));
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "hotkey" => match parse_hotkey(value) {
                Ok(hk) if hotkeys.len() < MAX_FILE_HOTKEYS => hotkeys.push(hk),
                Ok(_) => warnings.push(format!("ignoring extra hotkey on line {} (max {MAX_FILE_HOTKEYS})", lineno + 1)),
                Err(e) => warnings.push(format!("ignoring invalid hotkey {value:?} on line {}: {e}", lineno + 1)),
            },
            "save_dir" => {
                cfg.save_dir = if value.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(value))
                };
            }
            "autostart" => match parse_bool(value) {
                Some(b) => cfg.autostart = Some(b),
                None => warnings.push(format!("ignoring invalid boolean {value:?} for autostart")),
            },
            "check_updates" => match parse_bool(value) {
                Some(b) => cfg.check_updates = Some(b),
                None => warnings.push(format!("ignoring invalid boolean {value:?} for check_updates")),
            },
            "glass.blur_radius_px" | "glass.refraction_px" | "glass.dispersion"
            | "glass.tint_alpha" => parse_glass_field(&mut cfg.glass, &key, value, &mut warnings),
            // Unknown key: ignored by the daemon, but collected so
            // the editor can preserve the line verbatim across a save.
            _ => cfg.extra.push((key, value.to_string())),
        }
    }
    if !hotkeys.is_empty() {
        cfg.hotkeys = Some(hotkeys);
    }
    (cfg, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_text_parses_all_keys() {
        let text = "\
# comment
hotkey = printscreen
hotkey = ctrl+alt+shift+s
save_dir = D:\\Shots # keeps hash
check_updates = off
autostart = yes
glass.blur_radius_px = 25
glass.refraction_px = 8
glass.dispersion = 0.63
glass.tint_alpha = 0
unknown_future_key = whatever
";
        let (cfg, warnings) = parse_config_text(text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            cfg.hotkeys,
            Some(vec![
                Hotkey::new(Key::PrintScreen),
                parse_hotkey("ctrl+alt+shift+s").unwrap(),
            ])
        );
        assert_eq!(cfg.save_dir, Some(PathBuf::from("D:\\Shots # keeps hash")));
        assert_eq!(cfg.check_updates, Some(false));
        assert_eq!(cfg.autostart, Some(true));
        assert_eq!(cfg.glass.blur_radius_px, 25.0);
        assert_eq!(cfg.glass.refraction_px, 8.0);
        assert_eq!(cfg.glass.dispersion, 0.63);
        assert_eq!(cfg.glass.tint_alpha, 0.0);
        assert_eq!(cfg.extra, vec![("unknown_future_key".to_string(), "whatever".to_string())]);
    }

    #[test]
    fn config_text_skips_bad_lines_with_warnings() {
        let text = "\
hotkey = ctrl+banana+s
not a setting
check_updates = maybe
glass.dispersion = banana
hotkey = f9
";
        let (cfg, warnings) = parse_config_text(text);
        assert_eq!(cfg.hotkeys, Some(vec![parse_hotkey("f9").unwrap()]));
        assert_eq!(cfg.check_updates, None);
        assert_eq!(cfg.glass.dispersion, GlassStyle::default().dispersion);
        assert_eq!(warnings.len(), 4, "{warnings:?}");
    }

    #[test]
    fn glass_values_are_clamped() {
        let (cfg, _) = parse_config_text(
            "glass.blur_radius_px = 999\nglass.tint_alpha = -1\nglass.dispersion = inf\n",
        );
        assert_eq!(cfg.glass.blur_radius_px, 64.0);
        assert_eq!(cfg.glass.tint_alpha, 0.0);
        assert_eq!(cfg.glass.dispersion, GlassStyle::default().dispersion);
    }

    #[test]
    fn glass_float_prefix_parsing() {
        // `strtof` flavour carried over from the editor: a valid
        // numeric prefix wins, then the range clamp applies.
        assert_eq!(parse_clamped_float("25px", 0.0, 64.0), Some(25.0));
        assert_eq!(parse_clamped_float("999", 0.0, 64.0), Some(64.0));
        assert_eq!(parse_clamped_float("-1", 0.0, 0.5), Some(0.0));
        assert_eq!(parse_clamped_float("banana", 0.0, 64.0), None);
        assert_eq!(parse_clamped_float("inf", 0.0, 64.0), None);
        assert_eq!(parse_clamped_float("1e2", 0.0, 64.0), Some(64.0));
    }

    #[test]
    fn hotkey_spec_string_roundtrips() {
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
            let hk = parse_hotkey(spec).unwrap_or_else(|e| panic!("{spec}: {e}"));
            let canonical = hk.to_spec_string();
            assert_eq!(parse_hotkey(&canonical), Ok(hk), "{spec} -> {canonical}");
        }
        assert_eq!(
            parse_hotkey("ctrl+alt+shift+s").unwrap().to_spec_string(),
            "ctrl+alt+shift+s"
        );
        assert_eq!(Hotkey::new(Key::PrintScreen).to_spec_string(), "printscreen");
    }

    #[test]
    fn empty_config_is_all_defaults() {
        let (cfg, warnings) = parse_config_text("# nothing here\n\n");
        assert!(warnings.is_empty());
        assert_eq!(cfg.hotkeys, None);
        assert_eq!(cfg.check_updates, None);
        assert_eq!(cfg.glass, GlassStyle::default());
        assert!(cfg.extra.is_empty());
    }
}
