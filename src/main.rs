use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    match micky::cli::run(micky::cli::Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("micky: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}
