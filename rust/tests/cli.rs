//! CLI surface tests: clap parses the ClearML supervision command set, rejects
//! `stop` without `--now`, and keeps JSON flags for status/availability/once.

use clap::Parser;
use maritornes::cli::{Cli, Command};

fn parse(args: &[&str]) -> Cli {
    Cli::try_parse_from(std::iter::once("maritornes").chain(args.iter().copied())).unwrap()
}

#[test]
fn parses_install_availability_and_status_json() {
    assert!(matches!(
        parse(&["install", "--json"]).command,
        Command::Install { json: true }
    ));
    assert!(matches!(
        parse(&["availability", "--json"]).command,
        Command::Availability { json: true }
    ));
    assert!(matches!(
        parse(&["status", "--json"]).command,
        Command::Status { json: true }
    ));
    assert!(matches!(
        parse(&["once", "--json"]).command,
        Command::Once { json: true }
    ));
}

#[test]
fn parses_local_control_commands() {
    assert!(matches!(parse(&["pause"]).command, Command::Pause));
    assert!(matches!(parse(&["resume"]).command, Command::Resume));
    assert!(matches!(
        parse(&["drain"]).command,
        Command::Drain { undo: false }
    ));
    assert!(matches!(
        parse(&["drain", "--undo"]).command,
        Command::Drain { undo: true }
    ));
    assert!(matches!(
        parse(&["stop", "--now"]).command,
        Command::Stop { now: true }
    ));
    assert!(matches!(
        parse(&["uninstall", "--confirm"]).command,
        Command::Uninstall { confirm: true }
    ));
}

#[test]
fn stop_without_now_is_rejected_by_parser() {
    assert!(Cli::try_parse_from(["maritornes", "stop"]).is_err());
}

#[test]
fn legacy_reconcile_and_claim_commands_are_gone() {
    for cmd in ["reconcile", "claim", "apply-offer"] {
        assert!(
            Cli::try_parse_from(["maritornes", cmd]).is_err(),
            "{cmd} should not exist"
        );
    }
}

#[test]
fn parses_rotate_key_command() {
    assert!(matches!(parse(&["rotate-key"]).command, Command::RotateKey));
}

#[test]
fn global_config_flag_and_run_interval() {
    let cli = parse(&["--config", "/tmp/x.toml", "run", "--interval", "3"]);
    assert!(matches!(
        cli.command,
        Command::Run {
            interval: 3,
            once: false
        }
    ));
    assert_eq!(cli.config.unwrap(), std::path::PathBuf::from("/tmp/x.toml"));
}
