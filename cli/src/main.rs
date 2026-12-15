use std::process::ExitCode;

fn main() -> ExitCode {
    collate_cli::run_cli_from_args(std::env::args_os())
}
