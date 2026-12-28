//! 常駐同步 daemon 入口；一般由 `systemd --user` 啟動。

use std::process::ExitCode;

use savehub_cli::app;
use savehub_cli::cli::{self, CliError, Command};
use savehub_cli::ui::emit_error;

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let json_mode = raw_args.iter().any(|a| a == "--json");
    match cli::parse_daemon_args(raw_args).and_then(start) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            emit_error(&err, json_mode);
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
