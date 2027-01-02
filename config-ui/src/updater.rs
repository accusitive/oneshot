//! Update controls state for the settings window. Network checks and the
//! installer download run on a short-lived worker thread; the UI thread
//! only drains the result once per frame (same pattern as the recent-
//! screenshots engine). All manifest/HTTP/checksum logic is shared with
//! the daemon via `oneshot_common::update`.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use oneshot_common::update::{self, UpdateInfo};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Available,
    Success,
    Error,
}

enum Event {
    Checked(Result<Option<UpdateInfo>, String>),
    Installed(Result<(), String>),
}

pub struct Updater {
    rx: Option<Receiver<Event>>,
    pub available: Option<UpdateInfo>,
    pub checking: bool,
    pub downloading: bool,
    pub status: String,
    pub status_kind: StatusKind,
}

impl Updater {
    pub fn new() -> Self {
        Updater {
            rx: None,
            available: None,
            checking: false,
            downloading: false,
            status: String::new(),
            status_kind: StatusKind::Info,
        }
    }

    /// Seed the update the tray daemon already found (passed on the
    /// command line when the configurator is opened from the tray).
    pub fn set_available(&mut self, info: UpdateInfo) {
        let current = update::parse_version(update::current_version_str())
            .unwrap_or((0, 0, 0));
        if !update::is_newer(info.version, current) {
            return;
        }
        self.status = format!("Update available: v{}", info.version_str);
        self.status_kind = StatusKind::Available;
        self.available = Some(info);
    }

    pub fn start_check(&mut self) {
        if self.checking || self.downloading {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.checking = true;
        self.status = "Checking for updates...".to_string();
        self.status_kind = StatusKind::Info;
        std::thread::spawn(move || {
            update::record_check();
            let result = update::check();
            let _ = tx.send(Event::Checked(result));
        });
    }

    pub fn start_install(&mut self) {
        if self.checking || self.downloading {
            return;
        }
        let Some(info) = self.available.clone() else { return };
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.downloading = true;
        self.status = format!("Downloading update to v{}...", info.version_str);
        self.status_kind = StatusKind::Info;
        std::thread::spawn(move || {
            let result = update::download_and_install(&info);
            let _ = tx.send(Event::Installed(result));
        });
    }

    /// Drain worker results. Returns true when the installer was
    /// launched and the settings window should close so it can run.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = self.rx.as_ref() else { return false };
        let mut event = None;
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(ev) => {
                    event = Some(ev);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if let Some(event) = event {
            self.rx = None;
            match event {
                Event::Checked(Ok(Some(info))) => {
                    self.checking = false;
                    self.status = format!("Update available: v{}", info.version_str);
                    self.status_kind = StatusKind::Available;
                    self.available = Some(info);
                }
                Event::Checked(Ok(None)) => {
                    self.checking = false;
                    self.available = None;
                    self.status = format!(
                        "oneshot {} is up to date.",
                        update::current_version_str()
                    );
                    self.status_kind = StatusKind::Success;
                }
                Event::Checked(Err(e)) => {
                    self.checking = false;
                    self.status = format!("Update check failed: {e}");
                    self.status_kind = StatusKind::Error;
                }
                Event::Installed(Ok(())) => {
                    self.downloading = false;
                    self.status = "Installing update...".to_string();
                    self.status_kind = StatusKind::Success;
                    return true;
                }
                Event::Installed(Err(e)) => {
                    self.downloading = false;
                    self.status = format!("Update failed: {e}");
                    self.status_kind = StatusKind::Error;
                }
            }
        } else if disconnected {
            self.rx = None;
            if self.checking {
                self.checking = false;
                self.status = "Update check failed: worker stopped unexpectedly.".to_string();
                self.status_kind = StatusKind::Error;
            }
            if self.downloading {
                self.downloading = false;
                self.status = "Update failed: worker stopped unexpectedly.".to_string();
                self.status_kind = StatusKind::Error;
            }
        }
        false
    }
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}
