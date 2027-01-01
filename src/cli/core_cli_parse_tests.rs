//! CLI parse checks for fork tests that live in aoe-core. Core cannot name the
//! root crate's `Cli`, so these halves of `src/session/launch_identity.rs` and
//! `src/session/ledger_restart.rs` tests run here, unchanged.

use clap::Parser;

#[test]
fn pi_launch_reports_are_validated_and_pane_scoped() {
    let argv = [
        "aoe",
        "session",
        "report-launch",
        "--agent",
        "pi",
        "--account",
        "personal",
        "--launcher",
        "ledger-headroom",
        "--launch-profile",
        "personal-oss",
    ];
    assert!(crate::cli::Cli::try_parse_from(argv).is_ok());
    let mut invalid_argv = argv;
    invalid_argv[4] = "other";
    assert!(crate::cli::Cli::try_parse_from(invalid_argv).is_err());
}

#[test]
fn optional_report_command_does_not_change_legacy_cli() {
    assert!(crate::cli::Cli::try_parse_from([
        "aoe",
        "session",
        "report-launch",
        "--agent",
        "codex",
        "--account",
        "work",
        "--launcher",
        "ledger-headroom",
        "--launch-profile",
        "work"
    ])
    .is_ok());
    assert!(crate::cli::Cli::try_parse_from([
        "aoe",
        "session",
        "report-ledger-launch",
        "--supervised-exec",
        "--run-id",
        "run-next",
        "--restart-intent",
        "restart_abc"
    ])
    .is_ok());
    assert!(crate::cli::Cli::try_parse_from(["aoe", "session", "report-ledger-launch"]).is_err());
}
