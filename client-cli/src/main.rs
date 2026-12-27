use std::process::ExitCode;

use savehub_cli::app;
use savehub_cli::cli::{self, exit_code};

fn main() -> ExitCode {
    let invocation = match cli::parse_args(std::env::args().skip(1)) {
        Ok(inv) => inv,
        Err(err) => {
            eprintln!("錯誤：{}", err.message);
            return ExitCode::from(err.code);
        }
    };
    let json_mode = invocation.global.json;
    match app::execute(invocation) {
        Ok(()) => ExitCode::from(exit_code::OK),
        Err(err) => {
            if !json_mode || err.code != exit_code::ACTION_REQUIRED {
                eprintln!("錯誤：{}", err.message);
            }
            ExitCode::from(err.code)
        }
    }
}
