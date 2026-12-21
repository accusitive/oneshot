#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
mod frame;
mod platform;
mod png;

fn main() {
    let code = real_main();
    std::process::exit(code);
}

fn real_main() -> i32 {
    match config::parse_args(std::env::args().skip(1)) {
        config::ParseResult::Help => {
            platform::attach_parent_console();
            print!("{}", config::USAGE);
            0
        }
        config::ParseResult::Version => {
            platform::attach_parent_console();
            println!("oneshot {}", env!("CARGO_PKG_VERSION"));
            0
        }
        config::ParseResult::Error(msg) => {
            platform::attach_parent_console();
            eprint!("{msg}");
            2
        }
        config::ParseResult::Run(cfg) => platform::run(cfg),
    }
}
