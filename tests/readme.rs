//! Keeps the README true.

use clap::{CommandFactory, Parser};
use micky::cli::Cli;
use micky::tui::app::KEYS;

const README: &str = include_str!("../README.md");

#[test]
fn every_key_is_listed_and_no_other() {
    let rows = README.split("### Keys").nth(1).unwrap();
    let rows = rows.split("\n## ").next().unwrap();
    let rows: Vec<&str> = rows.lines().filter(|l| l.starts_with('|')).collect();
    let place = |screen: &Option<_>| match screen {
        Some(screen) => format!("{screen:?}"),
        None => "Everywhere".into(),
    };
    let want = KEYS.iter().map(|(screen, key, what)| {
        let screen = place(screen);
        format!("| {screen} | `{key}` | {what} |")
    });
    assert_eq!(rows[2..], want.collect::<Vec<_>>());
}

#[test]
fn every_command_works_as_written() {
    let blocks = README.split("```sh\n").skip(1);
    let blocks = blocks.map(|b| b.split("```").next().unwrap());
    let commands = blocks
        .flat_map(str::lines)
        .filter(|l| l.starts_with("micky"));
    let commands: Vec<&str> = commands.collect();
    assert_eq!(commands.len(), 4);
    for command in commands {
        let parsed = Cli::try_parse_from(command.split_whitespace());
        assert!(parsed.is_ok(), "{command}: {:?}", parsed.err());
    }
}

#[test]
fn every_option_is_listed_and_no_other() {
    let mut want = Vec::new();
    for command in Cli::command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
    {
        for name in command.get_arguments().filter_map(|a| a.get_long()) {
            if name != "help" {
                want.push(format!("| `--{name}` "));
            }
        }
    }
    want.sort();
    want.dedup();
    let rows = README.lines().filter(|l| l.starts_with("| `--"));
    let mut rows: Vec<String> = rows
        .map(|l| l[..l.find(" | ").unwrap() + 1].to_owned())
        .collect();
    rows.sort();
    assert_eq!(rows, want);
}
