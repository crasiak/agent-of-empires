//! Fork: the identity a launcher reports for the agent in a Session's live pane.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "kebab-case")]
pub enum LaunchAccount {
    Personal,
    #[serde(alias = "company")]
    #[cfg_attr(feature = "clap", value(alias = "company"))]
    Work,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "kebab-case")]
pub enum Launcher {
    Direct,
    Headroom,
    Ledger,
    LedgerHeadroom,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchIdentity {
    pub agent: String,
    pub account: LaunchAccount,
    pub launcher: Launcher,
    pub profile: String,
}

impl LaunchIdentity {
    pub fn codes(&self) -> (&str, &str) {
        let account = match self.account {
            LaunchAccount::Personal => "p",
            LaunchAccount::Work => "w",
            LaunchAccount::Unknown => "?",
        };
        let launcher = match self.launcher {
            Launcher::Direct => "d",
            Launcher::Headroom => "h",
            Launcher::Ledger => "l",
            Launcher::LedgerHeadroom => "lh",
            Launcher::Unknown => "?",
        };
        (account, launcher)
    }

    pub fn profile_suffix(&self) -> &'static str {
        if self.agent == "pi" && self.profile.split(['-', '_']).any(|part| part == "oss") {
            ":oss"
        } else {
            ""
        }
    }

    pub fn description(&self) -> String {
        let account = match self.account {
            LaunchAccount::Personal => "personal",
            LaunchAccount::Work => "work",
            LaunchAccount::Unknown => "unknown account",
        };
        let launcher = match self.launcher {
            Launcher::Direct => "direct",
            Launcher::Headroom => "Headroom",
            Launcher::Ledger => "Ledger",
            Launcher::LedgerHeadroom => "Ledger + Headroom",
            Launcher::Unknown => "unknown launcher",
        };
        format!(
            "{} / {account} / {launcher} (profile: {})",
            self.agent, self.profile
        )
    }
}
