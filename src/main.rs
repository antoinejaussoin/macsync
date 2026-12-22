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
mod walk;

use std::io::IsTerminal;

use config::EXAMPLE_CONFIG;
use paths::{config_path, data_dir, state_path};

/// User-facing version from the repo-root `VERSION` file (edit that file and rebuild).
pub fn version() -> &'static str {
    include_str!("../VERSION").trim()
}

fn usage() -> String {
    format!(
        "\
macsync {version} — dated, hard-linked rsync snapshots

Usage:
  macsync                     Open the TUI
  macsync --interactive       Open the TUI
  macsync --daemon            Run the scheduler in the foreground
  macsync --install-daemon    Install and start the user service
  macsync --uninstall-daemon  Stop and remove the user service
  macsync --version           Print the version and exit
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
        version = version(),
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
        Some("--version") | Some("-V") => {
            println!("macsync {}", version());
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

#[cfg(test)]
mod tests {
    #[test]
    fn version_file_is_a_single_nonempty_line() {
        let v = super::version();
        assert!(!v.is_empty());
        assert!(!v.contains('\n'));
        assert_eq!(v, include_str!("../VERSION").trim());
    }
}
