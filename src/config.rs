use std::path::PathBuf;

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
}

#[derive(Debug, Clone)]
pub struct Config {
    pub hotkeys: Vec<Hotkey>,
    /// True when the user explicitly passed --key (single binding).
    /// Used for error policy: an explicitly requested binding that cannot
    /// be grabbed is fatal; with the default bindings we only require one
    /// of them to succeed.
    pub key_specified: bool,
    pub save_dir: Option<PathBuf>,
    /// Daily background update check (Windows). Command-line
    /// --no-check-update forces this off; the config file can too.
    pub check_updates: bool,
    pub daemonize: bool,
}

impl Config {
    pub fn defaults() -> Self {
        Config {
            hotkeys: vec![
                Hotkey::new(Key::PrintScreen),
                Hotkey {
                    ctrl: true,
                    alt: true,
                    shift: true,
                    super_key: false,
                    key: Key::Char(b'S'),
                },
            ],
            key_specified: false,
            save_dir: None,
            check_updates: true,
            daemonize: false,
        }
    }
}

pub const USAGE: &str = "\
oneshot - lightweight screenshot daemon

Usage: oneshot [options]

Options:
  --key <spec>       Global hotkey, e.g. ctrl+alt+shift+s, super+shift+s,
                     printscreen, f9. Modifiers: ctrl, alt, shift, super.
                     Keys: a-z, 0-9, f1-f12, printscreen, insert, delete,
                     home, end.
                     Default: printscreen and ctrl+alt+shift+s
  --save-dir <dir>   Initial directory in the Ctrl+S save dialog
                     (default: ~/Pictures/Screenshots)
  --daemonize        Linux: fork into the background (Windows: resident tray app)
  --check-update     Check GitHub for a newer release, print the result, exit
                     (Windows only; the tray app also checks once a day)
  --no-check-update  Disable the daily background update check
  -h, --help         Show this help
  -V, --version      Show version

Once running:
  Press the hotkey, drag to select a region, then:
    Enter or Ctrl+C   copy the selection (or full screen) to the clipboard
    Ctrl+S            save the selection as PNG (save-file dialog)
    Esc               cancel

Values from the config file (see README) apply unless overridden here.
";

pub enum ParseResult {
    Run(Config),
    Help,
    Version,
    CheckUpdate,
    Error(String),
}

pub fn parse_args<I: Iterator<Item = String>>(args: I) -> ParseResult {
    let mut cfg = Config::defaults();
    let mut no_check_update = false;
    let mut it = args;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return ParseResult::Help,
            "-V" | "--version" => return ParseResult::Version,
            "--key" => match it.next() {
                Some(spec) => match parse_hotkey(&spec) {
                    Ok(hk) => {
                        cfg.hotkeys = vec![hk];
                        cfg.key_specified = true;
                    }
                    Err(e) => return ParseResult::Error(format!("--key {spec:?}: {e}\n\n{USAGE}")),
                },
                None => return ParseResult::Error("--key requires a value\n\n".to_string() + USAGE),
            },
            "--save-dir" => match it.next() {
                Some(dir) => cfg.save_dir = Some(PathBuf::from(dir)),
                None => return ParseResult::Error("--save-dir requires a value\n\n".to_string() + USAGE),
            },
            "--daemonize" => cfg.daemonize = true,
            "--no-check-update" => no_check_update = true,
            "--check-update" => return ParseResult::CheckUpdate,
            other => {
                // Support --key=spec / --save-dir=dir forms too.
                if let Some(spec) = other.strip_prefix("--key=") {
                    match parse_hotkey(spec) {
                        Ok(hk) => {
                            cfg.hotkeys = vec![hk];
                            cfg.key_specified = true;
                        }
                        Err(e) => {
                            return ParseResult::Error(format!("--key {spec:?}: {e}\n\n{USAGE}"))
                        }
                    }
                } else if let Some(dir) = other.strip_prefix("--save-dir=") {
                    cfg.save_dir = Some(PathBuf::from(dir));
                } else {
                    return ParseResult::Error(format!("unknown argument: {other}\n\n{USAGE}"));
                }
            }
        }
    }
    // Persisted settings (config file) sit *under* the command line:
    // an explicit --key/--save-dir/--no-check-update always wins.
    let persisted = load_persisted();
    merge_persisted(&mut cfg, &persisted, no_check_update);
    ParseResult::Run(cfg)
}

// ---------------------------------------------------------------------------
// Persisted configuration (the file the Configure… dialog writes).
//
// Deliberately a flat `key = value` text format with `#` comments — no
// sections, no quoting — so both this daemon and the Rust config
// editor (config-ui) can read/write it without a TOML dependency
// anywhere. Unknown keys are ignored here and preserved verbatim by
// the editor.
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
/// range-clamped) here so the file has one owner of the ranges; the
/// daemon itself never renders glass.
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

/// What's actually in the config file. `None` fields mean "not set in
/// the file" (fall back to built-in defaults), as opposed to an
/// explicit value. `autostart`/`glass` are recorded for the editor and
/// ignored by the daemon beyond validation.
#[derive(Debug, Clone)]
#[allow(dead_code)] // autostart/glass: editor-owned, daemon never reads them
pub struct PersistedConfig {
    pub hotkeys: Option<Vec<Hotkey>>,
    pub save_dir: Option<PathBuf>,
    pub autostart: Option<bool>,
    pub check_updates: Option<bool>,
    pub glass: GlassStyle,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        PersistedConfig {
            hotkeys: None,
            save_dir: None,
            autostart: None,
            check_updates: None,
            glass: GlassStyle::default(),
        }
    }
}

/// Where the config file lives: `%LOCALAPPDATA%\oneshot\config.ini` on
/// Windows (next to the updater's `update-check.txt`),
/// `$XDG_CONFIG_HOME/oneshot/config.ini` or `~/.config/oneshot/config.ini`
/// on Linux.
pub fn config_file_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("oneshot").join("config.ini"))
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("oneshot").join("config.ini"));
            }
        }
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join(".config")
                .join("oneshot")
                .join("config.ini"),
        )
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// Read the persisted config, or defaults when there is no file (the
/// normal first-run state). Invalid lines are reported on stderr and
/// skipped; one bad line never stops the daemon from starting.
pub fn load_persisted() -> PersistedConfig {
    let Some(path) = config_file_path() else {
        return PersistedConfig::default();
    };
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

fn parse_glass_field(
    style: &mut GlassStyle,
    key: &str,
    value: &str,
    warnings: &mut Vec<String>,
) {
    let (slot, lo, hi): (&mut f32, f32, f32) = match key {
        "glass.blur_radius_px" => (&mut style.blur_radius_px, 0.0, 64.0),
        "glass.refraction_px" => (&mut style.refraction_px, 0.0, 40.0),
        "glass.dispersion" => (&mut style.dispersion, 0.0, 2.0),
        "glass.tint_alpha" => (&mut style.tint_alpha, 0.0, 0.5),
        _ => return,
    };
    match value.trim().parse::<f32>() {
        Ok(v) if v.is_finite() => *slot = v.clamp(lo, hi),
        _ => warnings.push(format!("ignoring invalid value {value:?} for {key}")),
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
            _ => {} // unknown key: the editor preserves it; we ignore it
        }
    }
    if !hotkeys.is_empty() {
        cfg.hotkeys = Some(hotkeys);
    }
    (cfg, warnings)
}

/// Layer persisted settings under the command line in `cfg`.
/// `no_check_update` is the explicit CLI flag, which beats the file.
pub fn merge_persisted(cfg: &mut Config, file: &PersistedConfig, no_check_update: bool) {
    if !cfg.key_specified {
        if let Some(hotkeys) = &file.hotkeys {
            if !hotkeys.is_empty() {
                cfg.hotkeys = hotkeys.clone();
            }
        }
    }
    if cfg.save_dir.is_none() {
        cfg.save_dir = file.save_dir.clone();
    }
    cfg.check_updates = !no_check_update && file.check_updates.unwrap_or(true);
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
    fn merge_layers_file_under_cli() {
        let (file, _) = parse_config_text(
            "hotkey = f9\nsave_dir = /from/file\ncheck_updates = false\n",
        );

        // No CLI overrides: file wins over built-in defaults.
        let mut cfg = Config::defaults();
        merge_persisted(&mut cfg, &file, false);
        assert_eq!(cfg.hotkeys, vec![parse_hotkey("f9").unwrap()]);
        assert_eq!(cfg.save_dir, Some(PathBuf::from("/from/file")));
        assert!(!cfg.check_updates);

        // Explicit CLI hotkey/save-dir win; --no-check-update's file
        // counterpart cannot re-enable a CLI-disabled check either.
        let mut cli = Config::defaults();
        cli.hotkeys = vec![parse_hotkey("f10").unwrap()];
        cli.key_specified = true;
        cli.save_dir = Some(PathBuf::from("/from/cli"));
        merge_persisted(&mut cli, &file, true);
        assert_eq!(cli.hotkeys, vec![parse_hotkey("f10").unwrap()]);
        assert_eq!(cli.save_dir, Some(PathBuf::from("/from/cli")));
        assert!(!cli.check_updates);

        // File re-enabling cannot beat the CLI flag.
        let (file_on, _) = parse_config_text("check_updates = true\n");
        let mut cfg = Config::defaults();
        merge_persisted(&mut cfg, &file_on, true);
        assert!(!cfg.check_updates);
    }

    #[test]
    fn empty_config_is_all_defaults() {
        let (cfg, warnings) = parse_config_text("# nothing here\n\n");
        assert!(warnings.is_empty());
        assert_eq!(cfg.hotkeys, None);
        assert_eq!(cfg.check_updates, None);
        assert_eq!(cfg.glass, GlassStyle::default());
    }
}
