//! `aoe tmux` command implementation

use anyhow::Result;
use clap::{Args, Subcommand};

#[derive(Subcommand)]
pub enum TmuxCommands {
    /// Output session info for use in custom tmux status bar
    ///
    /// Add this to your ~/.tmux.conf:
    ///   set -g status-right "#(aoe tmux status)"
    Status(TmuxStatusArgs),
    /// Select a shell-free lean bar or the existing detailed bar, and update live sessions.
    Profile(TmuxProfileArgs),
}

#[derive(clap::ValueEnum, Clone, Copy)]
pub enum ProfileSelection {
    Lean,
    Detailed,
    Inherit,
}

#[derive(Args)]
pub struct TmuxProfileArgs {
    #[arg(value_enum)]
    selection: ProfileSelection,
    /// Stable session ID in the selected AoE profile.
    #[arg(long, conflicts_with = "group")]
    session: Option<String>,
    /// Group path, including its descendants. Session overrides still win.
    #[arg(long)]
    group: Option<String>,
}

pub async fn run_profile(profile: &str, args: TmuxProfileArgs) -> Result<()> {
    use crate::tmux::status_profile::{StatusProfile, StatusProfileRequest};
    let selection = match args.selection {
        ProfileSelection::Lean => Some(StatusProfile::Lean),
        ProfileSelection::Detailed => Some(StatusProfile::Detailed),
        ProfileSelection::Inherit => None,
    };
    let client = crate::acp::client::HttpClient::new(super::daemon_start::require_daemon().await?)?;
    let reply = client
        .set_status_profile(&StatusProfileRequest {
            profile: profile.to_owned(),
            session: args.session,
            group: args.group,
            selection,
        })
        .await?;
    println!("{}", serde_json::to_string_pretty(&reply)?);
    if reply["failed"]
        .as_array()
        .is_some_and(|failures| !failures.is_empty())
    {
        anyhow::bail!("Saved selection, but some live sessions could not be updated");
    }
    Ok(())
}

#[derive(Args)]
pub struct TmuxStatusArgs {
    /// Output format (text or json)
    #[arg(short, long, default_value = "text")]
    format: String,
}

#[tracing::instrument(target = "tmux.status", skip_all)]
pub fn run_status(args: TmuxStatusArgs) -> Result<()> {
    use crate::tmux::status_bar::get_session_info_for_current;

    match get_session_info_for_current() {
        Some(info) => {
            if args.format == "json" {
                let json = serde_json::json!({
                    "title": info.title,
                    "branch": info.branch,
                    "sandbox": info.sandbox,
                });
                println!("{}", serde_json::to_string(&json)?);
            } else {
                let mut output = format!("aoe: {}", info.title);
                if let Some(b) = &info.branch {
                    output.push_str(" | ");
                    output.push_str(b);
                }
                if let Some(s) = &info.sandbox {
                    output.push_str(" [");
                    output.push_str(s);
                    output.push(']');
                }
                print!("{}", output);
            }
        }
        None => {
            if args.format == "json" {
                println!("null");
            }
        }
    }

    Ok(())
}
