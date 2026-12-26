//! Agent of Empires library: core functionality for the terminal session manager.

#![deny(rustdoc::private_intra_doc_links)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod acp;
pub mod agents;
pub mod breakout;
pub mod build_info;
#[cfg(test)]
#[path = "../build_web_dist.rs"]
mod build_web_dist;
pub mod cli;
pub mod containers;
pub mod daemon;
pub mod events;
pub mod file_watch;
pub mod git;
pub mod github;
pub mod hooks;
pub mod json_probe;
pub mod ledger_run;
pub mod logging;
pub mod mcp_oauth;
pub mod migrations;
pub mod plugin;
pub mod process;
mod public_network;
pub(crate) mod runtime_work;
pub mod server;
pub mod session;
pub mod session_search;
pub mod sound;
mod status_hooks;
pub mod task_util;
pub mod telemetry;
pub mod terminal;
/// Machine-state dump a test prints when it panics.
#[cfg(test)]
pub(crate) mod test_diag;
/// Shared exclusion for the participating server/session environment guards.
#[cfg(any(test, debug_assertions))]
pub(crate) mod test_env_lock;
#[doc(hidden)]
pub mod test_require;
pub(crate) mod theme;
pub use aoe_daemon_client::time;
pub mod tips;
pub mod tmux;
pub mod tui;
pub mod update;
pub mod usage;
mod util;
mod yaml;
