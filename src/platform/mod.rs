//! Platform dispatch. Exactly one backend is compiled in per target.
//! Both backends share the same shape: `run(Config) -> exit code`, blocking
//! in the OS event loop on a single thread, zero idle allocations.

#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod linux;

#[cfg(windows)]
pub use windows::{attach_parent_console, local_now, run};

#[cfg(target_os = "linux")]
pub use linux::{attach_parent_console, local_now, run};

#[cfg(not(any(windows, target_os = "linux")))]
pub fn attach_parent_console() {}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn local_now() -> (i32, u32, u32, u32, u32, u32) {
    crate::frame::utc_now()
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn run(_config: oneshot::config::Config) -> i32 {
    eprintln!("oneshot: this platform is not supported yet (Windows and X11/Linux are the initial targets)");
    1
}
