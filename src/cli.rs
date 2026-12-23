//! Command line types and handlers.

use clap::{CommandFactory, Parser};

use crate::error::Result;

#[derive(Debug, Parser)]
#[command(name = "micky", version, about)]
pub struct Cli {}

pub fn run(_cli: Cli) -> Result<()> {
    // No commands yet, so show what there is.
    Cli::command().print_help()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn wrong_usage_exits_with_2() {
        let e = Cli::try_parse_from(["micky", "--nonsense"]).unwrap_err();
        assert_eq!(e.exit_code(), 2);
    }
}
