//! Daemon-side configuration: command-line parsing and layering the
//! persisted file under it. The file syntax itself (hotkey specs,
//! `PersistedConfig`, `GlassStyle`, the config-file location) lives
//! in the shared `oneshot_common` crate and is re-exported here
//! so existing `oneshot::config::*` paths keep working.

use std::path::PathBuf;

pub use oneshot_common::{
    config_dir, config_file_path, default_hotkeys, load_persisted, parse_config_text,
    parse_hotkey, GlassStyle, Hotkey, Key, PersistedConfig,
};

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
            hotkeys: default_hotkeys(),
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
