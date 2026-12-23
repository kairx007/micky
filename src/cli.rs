//! Command line types and handlers.

use std::io::Write;

use clap::{CommandFactory, Parser, Subcommand};

use crate::devices::{AudioBackend, CpalBackend, visible};
use crate::error::Result;
use crate::types::MicInfo;

#[derive(Debug, Parser)]
#[command(name = "micky", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List microphones
    List {
        /// Also show virtual inputs, such as Teams
        #[arg(long)]
        all: bool,
    },
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Some(Command::List { all }) => list(&CpalBackend, all, &mut std::io::stdout()),
        None => Ok(Cli::command().print_help()?),
    }
}

fn list(backend: &dyn AudioBackend, all: bool, out: &mut dyn Write) -> Result<()> {
    let mics = backend.list()?;
    let shown = visible(&mics, all);
    if shown.is_empty() {
        writeln!(out, "No microphones found.")?;
    } else {
        write_table(&shown, out)?;
    }
    let hidden = mics.len() - shown.len();
    if hidden > 0 {
        let inputs = if hidden == 1 { "input" } else { "inputs" };
        writeln!(
            out,
            "\n{hidden} virtual {inputs} hidden. Show with: micky list --all"
        )?;
    }
    Ok(())
}

fn write_table(mics: &[MicInfo], out: &mut dyn Write) -> std::io::Result<()> {
    let name_width = mics.iter().map(|m| m.name.chars().count()).max();
    let name_width = name_width.unwrap_or(0).max("NAME".len());
    writeln!(
        out,
        "  {:name_width$}  {:10}  {:>8}  CHANNELS",
        "NAME", "TYPE", "RATE"
    )?;
    for m in mics {
        let marker = if m.is_default { '*' } else { ' ' };
        let rate = format!("{} Hz", m.sample_rate);
        let channels = match m.channels {
            1 => "mono".into(),
            2 => "stereo".into(),
            n => n.to_string(),
        };
        writeln!(
            out,
            "{marker} {:name_width$}  {:10}  {rate:>8}  {channels}",
            m.name,
            m.transport.label()
        )?;
    }
    if mics.iter().any(|m| m.is_default) {
        writeln!(out, "\n* default input")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::tests::mic;
    use crate::types::Transport;

    struct Fixed(Vec<MicInfo>);

    impl AudioBackend for Fixed {
        fn list(&self) -> Result<Vec<MicInfo>> {
            Ok(self.0.clone())
        }
    }

    fn list_output(mics: Vec<MicInfo>, all: bool) -> String {
        let mut out = Vec::new();
        list(&Fixed(mics), all, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn desk() -> Vec<MicInfo> {
        vec![
            MicInfo {
                is_default: true,
                ..mic("a", "Mikrofon für Büro", Transport::BuiltIn)
            },
            MicInfo {
                sample_rate: 8_000,
                channels: 2,
                ..mic("b", "Headset", Transport::Bluetooth)
            },
            mic("c", "Teams", Transport::Virtual),
        ]
    }

    #[test]
    fn list_hides_virtual_inputs_and_counts_them() {
        assert_eq!(
            list_output(desk(), false),
            "  NAME               TYPE            RATE  CHANNELS\n\
             * Mikrofon für Büro  Built-in    48000 Hz  mono\n\
             \x20 Headset            Bluetooth    8000 Hz  stereo\n\
             \n* default input\n\
             \n1 virtual input hidden. Show with: micky list --all\n"
        );
    }

    #[test]
    fn list_all_shows_everything() {
        let out = list_output(desk(), true);
        assert!(out.contains("  Teams              Virtual     48000 Hz  mono\n"));
        assert!(!out.contains("hidden"));
    }

    #[test]
    fn an_empty_list_is_a_message_not_an_error() {
        assert_eq!(list_output(vec![], false), "No microphones found.\n");
        let only_virtual = list_output(vec![desk().remove(2)], false);
        assert!(only_virtual.starts_with("No microphones found.\n"));
        assert!(only_virtual.contains("1 virtual input hidden"));
    }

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
