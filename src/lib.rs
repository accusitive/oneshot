//! Library surface of the `oneshot` daemon. The persisted-config
//! parser shared with the `oneshot-config` settings window lives in
//! the `oneshot_common` crate; `config` re-exports it alongside
//! the daemon's own command-line parsing.

pub mod config;
