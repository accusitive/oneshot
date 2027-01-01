#![cfg_attr(windows, windows_subsystem = "windows")]

mod frame;
mod platform;
mod png;
mod update;

fn main() {
    let code = real_main();
    std::process::exit(code);
}

fn real_main() -> i32 {
    match oneshot::config::parse_args(std::env::args().skip(1)) {
        oneshot::config::ParseResult::Help => {
            platform::attach_parent_console();
            print!("{}", oneshot::config::USAGE);
            0
        }
        oneshot::config::ParseResult::Version => {
            platform::attach_parent_console();
            println!("oneshot {}", env!("CARGO_PKG_VERSION"));
            0
        }
        oneshot::config::ParseResult::Error(msg) => {
            platform::attach_parent_console();
            eprint!("{msg}");
            2
        }
        oneshot::config::ParseResult::CheckUpdate => {
            platform::attach_parent_console();
            update::cli_check()
        }
        oneshot::config::ParseResult::Run(cfg) => platform::run(cfg),
    }
}
