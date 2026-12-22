mod backup;
mod config;
mod engine;
mod fsinfo;
mod integrity;
mod lock;
mod logutil;
mod notify;
mod paths;
mod progress;
mod retention;
mod rsync;
mod schedule;
mod service;
mod state;
mod stats;
mod tui;

use std::io::IsTerminal;

use config::EXAMPLE_CONFIG;
use paths::{config_path, data_dir, state_path};

fn usage() -> String {
    format!(
        "\
macsync — dated, hard-linked rsync snapshots

Usage:
  macsync                     Open the TUI
  macsync --interactive       Open the TUI
  macsync --daemon            Run the scheduler in the foreground
  macsync --install-daemon    Install and start the user service
  macsync --uninstall-daemon  Stop and remove the user service
  macsync --help              Print this help and a config example
  macsync --test-notify       Send a test ntfy.sh notification and exit

Any other argument prints this text on stderr and exits with status 2.

Paths (same directory as the binary unless overridden):
  config  {config}  (MACSYNC_CONFIG overrides)
  state   {state}   (MACSYNC_HOME overrides the data dir)
  logs    {data}/logs/

Example config.toml:

{example}
",
        config = config_path().display(),
        state = state_path().display(),
        data = data_dir().display(),
        example = EXAMPLE_CONFIG.trim_end()
    )
}

fn run_tui() {
    if let Err(e) = tui::run() {
        eprintln!("macsync: {e}");
        std::process::exit(1);
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--interactive") => {
            if args.next().is_some() {
                eprint!("{}", usage());
                std::process::exit(2);
            }
            if !std::io::stdin().is_terminal() {
                eprintln!("macsync: TUI requires a terminal; use --daemon for the scheduler");
                std::process::exit(1);
            }
            run_tui();
        }
        Some("--daemon") => {
            if args.next().is_some() {
                eprint!("{}", usage());
                std::process::exit(2);
            }
            if let Err(e) = engine::run_daemon() {
                eprintln!("macsync: {e}");
                std::process::exit(1);
            }
        }
        Some("--help") | Some("-h") => {
            print!("{}", usage());
            std::process::exit(0);
        }
        Some("--install-daemon") => {
            if args.next().is_some() {
                eprint!("{}", usage());
                std::process::exit(2);
            }
            match service::install_daemon() {
                Ok(msg) => println!("{msg}"),
                Err(e) => {
                    eprintln!("macsync: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("--uninstall-daemon") => {
            if args.next().is_some() {
                eprint!("{}", usage());
                std::process::exit(2);
            }
            match service::uninstall_daemon() {
                Ok(msg) => println!("{msg}"),
                Err(e) => {
                    eprintln!("macsync: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("--test-notify") => {
            if args.next().is_some() {
                eprint!("{}", usage());
                std::process::exit(2);
            }
            if let Err(e) = engine::run_test_notify() {
                eprintln!("macsync: {e}");
                std::process::exit(1);
            }
        }
        Some(_) => {
            eprint!("{}", usage());
            std::process::exit(2);
        }
    }
}
