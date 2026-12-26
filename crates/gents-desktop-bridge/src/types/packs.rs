use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct InstalledPacksView {
    pub packs: Vec<InstalledPackView>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct InstalledPackView {
    pub pack: String,
    pub installed: String,
    /// The installed archive's content digest, which a pack link pins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub source: Option<gents_protocol::operations::pack::PackSource>,
    pub latest: Option<String>,
    pub outdated: Option<bool>,
    pub error: Option<String>,
    /// What the registry says the pack is, read with its latest version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub description: Option<String>,
    /// The registry account that published it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub owner: Option<String>,
    /// The pack's source repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub repository: Option<String>,
    /// The pack's documentation or landing page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub homepage: Option<String>,
    /// The newest version the node's pack store holds. Absent, like the two
    /// fields after it, when the store is out of reach (a remote node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub available_version: Option<String>,
    /// The stored archives other than the installed one, newest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub other_stored_versions: Option<Vec<StoredPackVersionView>>,
    /// Whether the store no longer holds the installed archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub archive_missing: Option<bool>,
}

/// One archive of a pack held by the node's pack store.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct StoredPackVersionView {
    pub version: String,
    pub digest: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackSearchView {
    pub packs: Vec<FoundPackView>,
    pub has_more: bool,
    #[serde(flatten)]
    pagination: super::json::WireObject,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct FoundPackView {
    pub namespace: String,
    pub name: String,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub description: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub latest: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub kind: Option<Option<String>>,
    #[serde(flatten)]
    metadata: super::json::WireObject,
}

/// Registry reports may carry additional metadata. Retain it across the wire;
/// the registry, rather than the desktop bridge, owns its nested schema.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackInfoView {
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub namespace: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub name: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub latest: Option<Option<String>>,
    #[serde(flatten)]
    metadata: super::json::WireObject,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackInstallView {
    pub pack: String,
    pub digest: String,
    pub source: String,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub owner: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub would_write: Option<Option<bool>>,
    /// What a preview reports for review; an install's own report may omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub coordinate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub documents: Option<Vec<PackReviewDocumentView>>,
    /// The collections the pack's schemas declare; null when they can't be
    /// known before it installs.
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub collections: Option<Option<Vec<String>>>,
    /// The declared collections the node already has, which the install
    /// shares rather than creates; null when that can't be known before it
    /// installs.
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub shared_collections: Option<Option<Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub authority: Option<Vec<PackAuthorityAskView>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub inference_needs: Option<PackInferenceNeedsView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub host_tool_roots: Option<PackHostToolRootsView>,
    #[serde(flatten)]
    details: super::json::WireObject,
}

/// The folder of this node a pack's agents run their host tools in. A
/// preview reports the one review of it; an install reports one step per
/// agent, each granted or naming the command that grants it.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum PackHostToolRootsView {
    Review(PackHostToolRootReviewView),
    Steps(Vec<BTreeMap<String, Value>>),
}

/// One agent an install would let into its installer's folder.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackRootAgentView {
    /// The pack that ships it, as `namespace/name`.
    pub pack: String,
    /// The agent as its pack names it: the install's own key for it.
    pub agent: String,
    pub name: Option<String>,
    /// The Tools it selects.
    pub tools: String,
}

/// What a preview shows before the install's consent: the agents that will
/// run host tools under `root`, and the published folder the install grants
/// them reader on when it is allowed.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackHostToolRootReviewView {
    /// The Tools documents that take the installer's root, by id.
    pub tools: Vec<String>,
    /// The agents that select those Tools, by name.
    #[serde(default)]
    pub agents: Vec<String>,
    /// The same agents, each with the pack that ships it: what an install
    /// names back so that only what was shown is granted.
    #[serde(default)]
    pub rows: Vec<PackRootAgentView>,
    /// The folder the agents' host tools run under.
    pub root: String,
    /// The published folder an allowed install grants the agents reader on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub reader_on: Option<String>,
    /// Set instead of `reader_on` when no published folder covers `root`:
    /// nothing is granted, and the agents wait for a User to publish it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub unpublished_root: Option<String>,
    /// The CLI flag that allows the grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub granted_with: Option<String>,
}

/// The inference a pack and its dependencies need, by slot name: one binding
/// serves every pack that declares the slot. An install binds each required
/// slot or refuses.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackInferenceNeedsView {
    pub slots: Vec<PackInferenceSlotNeedView>,
    pub profiles: Vec<gents_documents::pack_origin::PackInferenceProfileOption>,
    /// The required slots the install would refuse as unbound.
    pub unbound: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackInferenceSlotNeedView {
    pub name: String,
    pub description: String,
    pub optional: bool,
    /// The coordinates of the packs that declare it.
    pub packs: Vec<String>,
    pub profile: Option<String>,
    /// The install chose `profile` itself: the slot is the pack's only
    /// required one and the node has one usable profile.
    pub automatic: bool,
}

/// One document a pack install would write.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackReviewDocumentView {
    pub collection: String,
    pub id: Option<String>,
    pub name: Option<String>,
    /// The tools a data tool surface declares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub tools: Option<Vec<String>>,
    /// The document's set fields as the install would write them, a
    /// backend's stored secret shown only by kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub content: Option<BTreeMap<String, Value>>,
}

/// What one of a pack's plugins asks of the host beyond a sealed sandbox.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackAuthorityAskView {
    pub plugin: String,
    pub asks: String,
}

/// The Engineer's core packs as the local node's home has them.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct DefaultPacksView {
    pub packs: Vec<DefaultPackView>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct DefaultPackView {
    pub pack: String,
    /// What the pack is for.
    pub purpose: String,
    /// What the Engineer lacks while the pack is not enabled.
    pub without: String,
    pub state: DefaultPackState,
    pub version: Option<String>,
    /// Why an unavailable pack cannot be installed, why an installed one is
    /// not on, or why its state is unknown.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum DefaultPackState {
    Installed,
    NotEnabled,
    Missing,
    Unavailable,
    /// Installed, and what it leaves on the Engineer could not be read;
    /// `reason` says why.
    Unknown,
}

/// What enabling left: every core pack's state after it, and the packs it
/// could not enable.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct DefaultPacksApprovalView {
    pub packs: Vec<DefaultPackView>,
    pub failed: Vec<DefaultPackFailureView>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct DefaultPackFailureView {
    pub pack: String,
    pub error: String,
    /// The pack is installed and a later step failed: enabling it again
    /// finishes it.
    #[serde(default)]
    pub installed: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackUpdateView {
    pub updated: Vec<String>,
    pub failed: Vec<PackUpdateFailureView>,
    pub current: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackUpdateFailureView {
    pub pack: String,
    pub error: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackRemoveView {
    pub pack: String,
    pub removed: BTreeMap<String, Value>,
    #[serde(
        default,
        deserialize_with = "super::json::present_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub owner: Option<Option<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackLoginView {
    pub registry: String,
    pub signed_in_as: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackLogoutView {
    pub registry: String,
    pub signed_out: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackAccountView {
    pub registry: String,
    pub account: PackAccountIdentityView,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackAccountIdentityView {
    pub username: String,
    #[serde(flatten)]
    metadata: super::json::WireObject,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackPluginSlotsView {
    pub plugins: Vec<PackPluginSlotView>,
    pub profiles: Vec<gents_documents::pack_origin::PackInferenceProfileOption>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackPluginSlotView {
    pub plugin: String,
    pub slot: String,
    pub profile: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct PackPluginBindingView {
    pub plugin: String,
    pub bound: Option<gents_protocol::operations::pack::ModelBinding>,
}

/// The JSON `gents automation job promote` reports for a promoted dynamic run.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct WorkflowPromoteView {
    pub tool: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct DynamicWorkflowsView {
    pub workflows: Vec<DynamicWorkflowSummary>,
    pub installed: Vec<InstalledWorkflowSummary>,
}

/// One installed job plugin: a workflow that is already a pack.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct InstalledWorkflowSummary {
    pub plugin: String,
    pub version: String,
    pub description: String,
    pub pack: Option<String>,
}

/// One dynamic script that ran, with its runs and the tools it became.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct DynamicWorkflowSummary {
    pub script_id: String,
    pub handle: String,
    #[cfg_attr(feature = "typegen", ts(type = "number"))]
    pub runs: u64,
    #[cfg_attr(feature = "typegen", ts(type = "number"))]
    pub last_run_at: u64,
    pub agent_did: Option<String>,
    pub latest_address: String,
    pub promoted_as: Vec<String>,
}

/// One dynamic run: its job view, script source and promotions.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
pub struct DynamicWorkflowView {
    pub view: gents_protocol::job::JobView,
    pub script: String,
    pub promoted_as: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /* the installed report names the registry's words on a pack when it
    read them, and stands without them when the registry had none */
    #[test]
    fn an_installed_pack_carries_what_the_registry_said_of_it() {
        let report: InstalledPacksView = serde_json::from_value(serde_json::json!({ "packs": [
            { "pack": "demo/research", "installed": "1.0.0", "digest": "sha256:0",
              "latest": "1.1.0", "outdated": true, "error": null,
              "description": "Searches the web", "owner": "demo",
              "repository": "https://github.com/demo/research",
              "homepage": "https://demo.example/research" },
            { "pack": "demo/offline", "installed": "0.2.0", "latest": null,
              "outdated": null, "error": "offline", "description": null, "owner": null,
              "repository": null, "homepage": null },
        ] }))
        .unwrap();
        assert_eq!(
            report.packs[0].description.as_deref(),
            Some("Searches the web")
        );
        assert_eq!(report.packs[0].owner.as_deref(), Some("demo"));
        assert_eq!(
            report.packs[0].repository.as_deref(),
            Some("https://github.com/demo/research")
        );
        assert_eq!(
            report.packs[0].homepage.as_deref(),
            Some("https://demo.example/research")
        );
        assert_eq!(report.packs[1].description, None);
        assert_eq!(report.packs[1].owner, None);
        assert_eq!(report.packs[1].repository, None);
        assert_eq!(report.packs[1].homepage, None);
        let sent = serde_json::to_value(&report.packs[1]).unwrap();
        assert!(sent.get("description").is_none());
        assert!(sent.get("owner").is_none());
        assert!(sent.get("repository").is_none());
        assert!(sent.get("homepage").is_none());
    }

    /* what the pack store holds comes through for a local node, and a
    remote node's report, which has no store to read, stands without it */
    #[test]
    fn an_installed_pack_carries_what_the_store_holds_of_it() {
        let report: InstalledPacksView = serde_json::from_value(serde_json::json!({ "packs": [
            { "pack": "demo/research", "installed": "1.4.0", "latest": null,
              "outdated": null, "error": null, "archive_missing": false,
              "available_version": "1.5.0",
              "other_stored_versions": [{ "version": "1.5.0", "digest": "sha256:b" }] },
            { "pack": "demo/gone", "installed": "0.2.0", "latest": null,
              "outdated": null, "error": null, "archive_missing": true,
              "available_version": null, "other_stored_versions": [] },
            { "pack": "demo/remote", "installed": "0.2.0", "latest": null,
              "outdated": null, "error": null },
        ] }))
        .unwrap();
        assert_eq!(report.packs[0].available_version.as_deref(), Some("1.5.0"));
        assert_eq!(
            report.packs[0].other_stored_versions,
            Some(vec![StoredPackVersionView {
                version: "1.5.0".to_owned(),
                digest: "sha256:b".to_owned(),
            }])
        );
        assert_eq!(report.packs[0].archive_missing, Some(false));
        assert_eq!(report.packs[1].archive_missing, Some(true));
        assert_eq!(report.packs[1].available_version, None);
        assert_eq!(report.packs[1].other_stored_versions, Some(Vec::new()));
        let sent = serde_json::to_value(&report.packs[2]).unwrap();
        assert!(sent.get("available_version").is_none());
        assert!(sent.get("other_stored_versions").is_none());
        assert!(sent.get("archive_missing").is_none());
    }
}

/// What an install refusal asks of the person in the install review.
pub use gents_protocol::operations::pack::{PackInstallRefusal, PackInstallRefusalClass};

/// A failed install: the bridge error, and the refusal the review asks about
/// where the install refused for one.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PackInstallError {
    #[serde(flatten)]
    pub error: Box<gents_store::client_error::BridgeError>,
    pub pack_refusal: Option<Box<PackInstallRefusal>>,
}
