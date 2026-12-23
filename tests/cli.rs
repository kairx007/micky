//! Runs the real program. Nothing here needs a mic, so it works on a build server too.

use std::process::{Command, Output, Stdio};

use serde_json::Value;

fn micky(args: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_micky"));
    command.args(args.split_whitespace()).stdin(Stdio::null());
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn help_lists_the_commands_and_hides_the_debugging_ones() {
    let run = micky("--help");
    assert_eq!(run.status.code(), Some(0));
    let help = text(&run.stdout);
    for command in ["list", "test", "record"] {
        assert!(help.contains(&format!("\n  {command} ")), "{help}");
    }
    for hidden in ["analyse", "optimise", "capture"] {
        assert!(!help.contains(&format!("\n  {hidden} ")), "{help}");
    }
}

#[test]
fn list_prints_one_json_document() {
    let run = micky("list --json --all");
    assert_eq!(run.status.code(), Some(0));
    let json: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(json["schema"], 1);
    assert!(json["mics"].is_array());
}

#[test]
fn wrong_usage_exits_with_2() {
    for args in [
        "--nonsense",
        "record --preset natural",
        "record --seconds 0",
        // There is no terminal here.
        "record",
        "",
    ] {
        let run = micky(args);
        assert_eq!(run.status.code(), Some(2), "{args}");
        assert!(run.stdout.is_empty() && !run.stderr.is_empty(), "{args}");
    }
    for args in [
        "record --json",
        "record --json --preset natural",
        "test --json --what",
    ] {
        let run = micky(args);
        assert_eq!(run.status.code(), Some(2), "{args}");
        let json: Value = serde_json::from_slice(&run.stdout).unwrap();
        assert_eq!(json["error"]["code"], "usage", "{args}");
    }
}

#[test]
fn an_unknown_mic_is_an_error_in_both_forms() {
    let run = micky("test there-is-no-such-mic");
    assert_eq!((run.status.code(), text(&run.stdout)), (Some(4), ""));
    let run = micky("record there-is-no-such-mic --seconds 1 --json");
    let json: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(run.status.code(), Some(4));
    assert_eq!(json["error"]["code"], "mic_not_found");
}
