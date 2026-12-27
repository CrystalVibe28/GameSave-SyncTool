//! 常駐同步 daemon 入口；一般由 `systemd --user` 啟動。

use std::process::ExitCode;

use savehub_cli::app;
use savehub_cli::cli::{self, CliError, Command};

fn main() -> ExitCode {
    match cli::parse_daemon_args(std::env::args().skip(1)).and_then(start) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("錯誤：{}", err.message);
            ExitCode::from(err.code)
        }
    }
}

fn start(inv: cli::Invocation) -> Result<(), CliError> {
    match inv.command {
        #[cfg(target_os = "linux")]
        Command::Watch {
            interval_secs,
            debounce_secs,
            poll_secs,
            ..
        } => {
            use savehub_cli::{daemon, watch::WatchConfig};
            let config = WatchConfig::from_cli(Vec::new(), interval_secs, debounce_secs, poll_secs, false, false);
            daemon::run(inv.global, config)
        }
        #[cfg(not(target_os = "linux"))]
        Command::Watch { .. } => Err(CliError::general("savehubd 僅支援 Linux")),
        _ => app::execute(inv),
    }
}
