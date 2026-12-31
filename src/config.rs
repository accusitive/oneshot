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
  -h, --help         Show this help
  -V, --version      Show version

Once running:
  Press the hotkey, drag to select a region, then:
    Enter or Ctrl+C   copy the selection (or full screen) to the clipboard
    Ctrl+S            save the selection as PNG (save-file dialog)
    Esc               cancel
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
    ParseResult::Run(cfg)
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
