//! The starter bundle this build carries: the packs
//! `release/starter-bundle.json` lists, in the order init installs them, and
//! the archive of each as `(coordinate, the .pack bytes)`. A release carries
//! exactly the builds it was tested with; a build made without
//! `make core-packs` carries the list and no archives. Every build carries
//! the synced Engineer persona of `crates/gents-core-packs/engineer`.

use serde::{Deserialize, Serialize};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/archives.rs"));
    include!(concat!(env!("OUT_DIR"), "/engineer.rs"));
}

/// Lean `Pack.CorePacks.StarterProfile`: how init and the explicit enable
/// wire one pack of the starter bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StarterProfile {
    Standard,
    ToolCaller,
    OptInDynamic,
}

impl StarterProfile {
    pub const ALL: [Self; 3] = [Self::Standard, Self::ToolCaller, Self::OptInDynamic];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::ToolCaller => "tool_caller",
            Self::OptInDynamic => "opt_in_dynamic",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|profile| profile.as_str() == text)
    }
}

/// One pack of a release's starter bundle: its coordinate, how it is wired,
/// the plugins its own manifest declares, what it is for and what the
/// Engineer lacks without it, as the init notice, `gents config pack starter`
/// and the desktop's card say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StarterPack {
    pub coordinate: &'static str,
    pub profile: StarterProfile,
    pub plugins: &'static [&'static str],
    pub purpose: &'static str,
    pub without: &'static str,
}

pub const fn archives() -> &'static [(&'static str, &'static [u8])] {
    embedded::ARCHIVES
}

pub const fn manifest() -> &'static [StarterPack] {
    embedded::MANIFEST
}

/// The Engineer's system prompt: `crates/gents-core-packs/engineer/prompts/engineer.md`.
pub const fn engineer_prompt() -> &'static str {
    embedded::PROMPT
}

/// The Engineer's `self_config` grant, as JSON: the one its Tools hold in
/// `crates/gents-core-packs/engineer/pack_config.json`.
pub const fn engineer_self_config_json() -> &'static str {
    embedded::SELF_CONFIG_JSON
}
