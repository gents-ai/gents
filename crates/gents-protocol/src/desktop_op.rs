//! Typed JSON request/response protocol for `gents __desktop-op`.
//!
//! The desktop shell delegates local pack management, dynamic workflow
//! promotion, and fresh-home provisioning to the bundled `gents` binary rather
//! than linking the runtime, pack compiler, or core pack archives itself.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::operations::pack::{EditedDocuments, InstalledPack, PackInstallRefusal};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DesktopOpRequest {
    EnsureStandardHome {
        home: PathBuf,
        desktop_root: PathBuf,
        node_name: String,
        tool_ceiling: String,
        #[serde(default)]
        tool_root: Option<PathBuf>,
        store_key_custody: String,
        default_packs: bool,
        #[serde(default)]
        registry: Option<String>,
    },
    SkillFileRead {
        contents: String,
    },
    PackInstalled {
        #[serde(default)]
        home: Option<PathBuf>,
        /// Pre-read node installations from a connected desktop client's
        /// authenticated User access; `None` resolves the local home's node in
        /// the sidecar when `home` is initialized.
        #[serde(default)]
        node_installed: Option<Vec<InstalledPack>>,
        #[serde(default)]
        registry: Option<String>,
    },
    PackSearch {
        #[serde(default)]
        home: Option<PathBuf>,
        #[serde(default)]
        registry: Option<String>,
        query: String,
        page: u32,
    },
    PackInfo {
        #[serde(default)]
        home: Option<PathBuf>,
        #[serde(default)]
        registry: Option<String>,
        package: String,
    },
    CorePacks {
        home: PathBuf,
    },
    EnableCorePacks {
        home: PathBuf,
        packs: Vec<String>,
    },
    PackInstall {
        home: PathBuf,
        package: String,
        #[serde(default)]
        registry: Option<String>,
        #[serde(default)]
        inference_slots: Vec<String>,
        #[serde(default)]
        edited: EditedDocuments,
        #[serde(default)]
        grant_authority: bool,
        #[serde(default)]
        preview: bool,
        #[serde(default)]
        expect_digest: Option<String>,
        #[serde(default)]
        root_agents: Option<Vec<String>>,
    },
    PackUpdate {
        home: PathBuf,
        #[serde(default)]
        package: Option<String>,
        #[serde(default)]
        registry: Option<String>,
        #[serde(default)]
        edited: EditedDocuments,
    },
    PackRemove {
        home: PathBuf,
        package: String,
        #[serde(default)]
        edited: EditedDocuments,
    },
    PackLogin {
        home: PathBuf,
        #[serde(default)]
        registry: Option<String>,
        token: String,
    },
    PackLogout {
        home: PathBuf,
        #[serde(default)]
        registry: Option<String>,
    },
    PackWhoami {
        home: PathBuf,
        #[serde(default)]
        registry: Option<String>,
    },
    PackPluginSlots {
        home: PathBuf,
    },
    PackPluginBind {
        home: PathBuf,
        plugin: String,
        #[serde(default)]
        profile: Option<String>,
    },
    PackWire {
        home: PathBuf,
        plugin: String,
        agent: String,
        #[serde(default)]
        targets_from: Vec<String>,
        #[serde(default)]
        remove: bool,
        #[serde(default)]
        preview: bool,
    },
    PackWireSources {
        home: PathBuf,
    },
    DynamicWorkflows {
        home: PathBuf,
    },
    DynamicWorkflow {
        home: PathBuf,
        selector: String,
    },
    PromoteWorkflow {
        home: PathBuf,
        selector: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        agent: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DesktopOpResponse {
    Ok {
        value: Value,
    },
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pack_refusal: Option<PackInstallRefusal>,
    },
}
