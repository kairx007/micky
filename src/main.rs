use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(micky::cli::main())
}
