use std::process::ExitCode;

use savehub_cli::app;
use savehub_cli::cli::{self, exit_code};
use savehub_cli::ui::emit_error;

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let wants_json = raw_args.iter().any(|a| a == "--json");
    let invocation = match cli::parse_args(raw_args) {
        Ok(inv) => inv,
        Err(err) => {
            emit_error(&err, wants_json);
            return ExitCode::from(err.code);
        }
    };
    let json_mode = invocation.global.json;
    match app::execute(invocation) {
        Ok(()) => ExitCode::from(exit_code::OK),
        Err(err) => {
            emit_error(&err, json_mode);
            ExitCode::from(err.code)
        }
    }
}
