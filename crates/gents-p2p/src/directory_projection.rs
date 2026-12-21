use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use gents_store::graphql::{escape_graphql_string, graphql_string_list_literal, rows};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub directory_key: String,
    pub node_did: String,
    pub source_did: String,
    pub display_name: String,
    pub agents: Vec<String>,
    pub agent_dids: Vec<String>,
    pub default_agent_did: String,
    pub runtime_state: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentInfo {
    pub agent_did: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceSnapshot {
    pub nodes: Vec<(String, String, String)>,
    pub agents: BTreeMap<String, Vec<AgentInfo>>,
    pub runtimes: BTreeMap<String, (String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectoryTickOutcome {
    pub upserted: BTreeSet<String>,
    pub refreshed: BTreeSet<String>,
    pub retracted: BTreeSet<String>,
}

#[async_trait]
pub trait DirectoryStore: Send + Sync {
    async fn load_source_snapshot(&self) -> Result<SourceSnapshot>;
    async fn list_directory_entries(
        &self,
        source_did: &str,
    ) -> Result<BTreeMap<String, DirectoryEntry>>;
    async fn upsert_directory_entry(&self, entry: &DirectoryEntry) -> Result<()>;
    async fn delete_directory_entry(&self, source_did: &str, node_did: &str) -> Result<()>;
}

pub fn directory_entry_key(source_did: &str, node_did: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(source_did.as_bytes());
    digest.update(b"\x1f");
    digest.update(node_did.as_bytes());
    format!(
        "dir-{}",
        bs58::encode(&digest.finalize()[..16]).into_string()
    )
}

/// DefraDB stores `NodeDirectoryEntry.last_seen` as `DateTime`, normalizing
/// offsets and sub-second precision; match that representation for fixpoints.
fn canonicalize_last_seen(updated_at: &str) -> String {
    let trimmed = updated_at.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match chrono::DateTime::parse_from_rfc3339(trimmed) {
        Ok(parsed) => parsed
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Secs, true),
        Err(_) => trimmed.to_string(),
    }
}

pub fn derive_directory_entries(
    source_did: &str,
    nodes: &[(String, String, String)],
    agents: &BTreeMap<String, Vec<AgentInfo>>,
    runtimes: &BTreeMap<String, (String, String)>,
) -> BTreeMap<String, DirectoryEntry> {
    nodes
        .iter()
        .filter(|(did, _, _)| !did.trim().is_empty())
        .map(|(did, display_name, default_agent_did)| {
            let mut infos = agents.get(did).cloned().unwrap_or_default();
            infos.sort_by(|a, b| {
                a.display_name
                    .cmp(&b.display_name)
                    .then_with(|| a.agent_did.cmp(&b.agent_did))
            });
            infos.dedup_by(|a, b| a.agent_did == b.agent_did);

            let names = infos.iter().map(|info| info.display_name.clone()).collect();
            let ids: Vec<String> = infos.iter().map(|info| info.agent_did.clone()).collect();
            let (runtime_state, updated_at) = runtimes.get(did).cloned().unwrap_or_default();
            (
                did.clone(),
                DirectoryEntry {
                    directory_key: directory_entry_key(source_did, did),
                    node_did: did.clone(),
                    source_did: source_did.to_string(),
                    display_name: display_name.clone(),
                    agents: names,
                    agent_dids: ids,
                    default_agent_did: default_agent_did.clone(),
                    runtime_state,
                    last_seen: canonicalize_last_seen(&updated_at),
                },
            )
        })
        .collect()
}

pub async fn reconcile_directory_tick(
    store: &dyn DirectoryStore,
    source_did: &str,
) -> Result<DirectoryTickOutcome> {
    let snapshot = store
        .load_source_snapshot()
        .await
        .context("load source snapshot")?;
    let desired = derive_directory_entries(
        source_did,
        &snapshot.nodes,
        &snapshot.agents,
        &snapshot.runtimes,
    );
    let existing = store
        .list_directory_entries(source_did)
        .await
        .context("list directory entries")?;

    let mut outcome = DirectoryTickOutcome::default();
    let mut first_error: Option<anyhow::Error> = None;
    for (did, entry) in &desired {
        match existing.get(did) {
            Some(row) if row == entry => {}
            Some(_) => match store.upsert_directory_entry(entry).await {
                Ok(()) => {
                    outcome.refreshed.insert(did.clone());
                }
                Err(error) => {
                    tracing::warn!(node_did = %did, error = %error, "directory entry refresh failed; continuing sweep");
                    if first_error.is_none() {
                        first_error =
                            Some(error.context(format!("refresh directory entry for {did}")));
                    }
                }
            },
            None => match store.upsert_directory_entry(entry).await {
                Ok(()) => {
                    outcome.upserted.insert(did.clone());
                }
                Err(error) => {
                    tracing::warn!(node_did = %did, error = %error, "directory entry upsert failed; continuing sweep");
                    if first_error.is_none() {
                        first_error =
                            Some(error.context(format!("upsert directory entry for {did}")));
                    }
                }
            },
        }
    }
    for did in existing.keys() {
        if !desired.contains_key(did) {
            match store.delete_directory_entry(source_did, did).await {
                Ok(()) => {
                    outcome.retracted.insert(did.clone());
                }
                Err(error) => {
                    tracing::warn!(node_did = %did, error = %error, "directory entry retraction failed; continuing sweep");
                    if first_error.is_none() {
                        first_error =
                            Some(error.context(format!("retract directory entry for {did}")));
                    }
                }
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(outcome)
}

/// The source rows a directory sweep projects; its own NodeDirectoryEntry
/// writes must not wake it again, and `NodeReadiness` is ignored because
/// directory projection is retraction-only.
const DIRECTORY_SOURCE_COLLECTIONS: [&str; 2] = ["Node", "Agent"];

pub async fn run_directory_projection(
    node: Arc<EmbeddedNode>,
    source_did: String,
    intervals: crate::p2p_reconcile::intervals::P2pIntervals,
    cancel: CancellationToken,
) -> Result<()> {
    if crate::peer_publication::idles(
        &node,
        gents_store::local::document_acp::Periodic::Directory,
        &cancel,
    )
    .await
    {
        return Ok(());
    }
    let store = GraphqlDirectoryStore::new(node.clone());
    let mut subscription = gents_store::subscription_source::subscribe_collections(
        &node,
        DIRECTORY_SOURCE_COLLECTIONS,
    )?;
    let mut subscription_open = true;
    let mut audience_changes = gents_store::subscription_source::subscribe_collections(
        &node,
        crate::p2p::broadcast_gating::BROADCAST_AUDIENCE_COLLECTIONS,
    )
    .ok();
    let mut connections = node.subscribe(&[events::EventName::PeerConnection]);
    let mut connections_open = true;
    let mut interval = nuclei::time::interval(intervals.pairing_sweep);
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let mut idle_logged = false;

    maybe_sweep_directory(&store, &source_did, &mut idle_logged).await;
    loop {
        nuclei::select! {
            _ = cancel.cancelled() => return Ok(()),
            _ = interval.tick() => maybe_sweep_directory(&store, &source_did, &mut idle_logged).await,
            connection = connections.recv(), if connections_open => {
                if connection.is_none() {
                    connections_open = false;
                    continue;
                }
                maybe_sweep_directory(&store, &source_did, &mut idle_logged).await;
            }
            change = async {
                match audience_changes.as_mut() {
                    Some(subscription) => subscription.recv().await,
                    None => std::future::pending().await,
                }
            }, if audience_changes.is_some() => {
                if change.is_none() {
                    audience_changes = None;
                    continue;
                }
                maybe_sweep_directory(&store, &source_did, &mut idle_logged).await;
            }
            batch = subscription.recv(), if subscription_open => {
                if batch.is_none() {
                    tracing::warn!("directory projection change subscription closed; continuing with periodic sweeps");
                    subscription_open = false;
                    continue;
                }
                maybe_sweep_directory(&store, &source_did, &mut idle_logged).await;
            }
        }
    }
}

async fn maybe_sweep_directory(
    store: &GraphqlDirectoryStore,
    source_did: &str,
    idle_logged: &mut bool,
) {
    if crate::p2p::broadcast_gating::observe_node_broadcast_activity(&store.node).await
        != crate::p2p::broadcast_gating::BroadcastActivity::Active
    {
        if !*idle_logged {
            tracing::debug!(
                source_did = %source_did,
                "directory projection idle: no connected peers, enrolled peers, replicators, or hubs"
            );
            *idle_logged = true;
        }
        return;
    }
    *idle_logged = false;
    sweep_directory(store, source_did).await;
}

async fn sweep_directory(store: &GraphqlDirectoryStore, source_did: &str) {
    if let Err(error) = gents_store::local::document_acp::ensure_node_publication(&store.node).await
    {
        tracing::warn!(%error, "directory publication awaiting device membership");
        return;
    }
    match reconcile_directory_tick(store, source_did).await {
        Ok(outcome) => {
            if !outcome.upserted.is_empty()
                || !outcome.refreshed.is_empty()
                || !outcome.retracted.is_empty()
            {
                tracing::info!(
                    upserted = ?outcome.upserted,
                    refreshed = ?outcome.refreshed,
                    retracted = ?outcome.retracted,
                    "reconciled fleet-discovery directory rows"
                );
            }
        }
        Err(error) => {
            tracing::warn!(error = %error, "directory projection reconcile sweep failed")
        }
    }
}

pub struct GraphqlDirectoryStore {
    node: Arc<EmbeddedNode>,
}

impl GraphqlDirectoryStore {
    pub fn new(node: Arc<EmbeddedNode>) -> Self {
        Self { node }
    }
}

#[async_trait]
impl DirectoryStore for GraphqlDirectoryStore {
    async fn load_source_snapshot(&self) -> Result<SourceSnapshot> {
        Ok(SourceSnapshot::default())
    }

    async fn list_directory_entries(
        &self,
        source_did: &str,
    ) -> Result<BTreeMap<String, DirectoryEntry>> {
        use gents_protocol::document_query::{
            fields::node_directory_entry as fields, Filter, Query, Selection,
        };
        let query = Query::select(
            Selection::new()
                .field(fields::DIRECTORY_KEY)
                .field(fields::NODE_DID)
                .field(fields::SOURCE_DID)
                .field(fields::DISPLAY_NAME)
                .field(fields::AGENTS)
                .field(fields::AGENT_DIDS)
                .field(fields::DEFAULT_AGENT_DID)
                .field(fields::RUNTIME_STATE)
                .field(fields::LAST_SEEN),
        )
        .filter(Filter::eq(fields::SOURCE_DID, source_did))
        .render();
        let response =
            gents_store::graphql::read_rendered(&self.node, &query, "query NodeDirectoryEntry")
                .await?;
        Ok(rows::<DirectoryRow>(&response, "NodeDirectoryEntry")?
            .into_iter()
            .filter_map(|row| {
                let directory_key = row.directory_key?.trim().to_string();
                if directory_key.is_empty() {
                    return None;
                }
                let did = row.node_did?.trim().to_string();
                if did.is_empty() {
                    return None;
                }
                let entry = DirectoryEntry {
                    directory_key,
                    node_did: did.clone(),
                    source_did: row.source_did.unwrap_or_default(),
                    display_name: row.display_name.unwrap_or_default(),
                    agents: row.agents.unwrap_or_default(),
                    agent_dids: row.agent_dids.unwrap_or_default(),
                    default_agent_did: row.default_agent_did.unwrap_or_default(),
                    runtime_state: row.runtime_state.unwrap_or_default(),
                    last_seen: row.last_seen.unwrap_or_default(),
                };
                Some((did, entry))
            })
            .collect())
    }

    async fn upsert_directory_entry(&self, entry: &DirectoryEntry) -> Result<()> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let mutation = upsert_directory_entry_mutation(
            entry,
            &now,
            &crate::p2p_reconcile::publisher_field(&self.node)?,
        );
        Ok(
            gents_store::config_client::ConfigAccess::write_local_response(
                &self.node,
                "p2p.upsert_node_directory",
                &mutation,
            )
            .await
            .map(|_| ())?,
        )
    }

    async fn delete_directory_entry(&self, source_did: &str, node_did: &str) -> Result<()> {
        let mutation = delete_directory_entry_mutation(source_did, node_did);
        Ok(
            gents_store::config_client::ConfigAccess::write_local_response(
                &self.node,
                "p2p.delete_node_directory",
                &mutation,
            )
            .await
            .map(|_| ())?,
        )
    }
}

fn upsert_directory_entry_mutation(entry: &DirectoryEntry, now: &str, publisher: &str) -> String {
    let node_did = escape_graphql_string(&entry.node_did);
    let directory_key =
        escape_graphql_string(&directory_entry_key(&entry.source_did, &entry.node_did));
    let source_did = escape_graphql_string(&entry.source_did);
    let display_name = escape_graphql_string(&entry.display_name);
    let agents = graphql_string_list_literal(entry.agents.iter().map(String::as_str));
    let agent_dids = graphql_string_list_literal(entry.agent_dids.iter().map(String::as_str));
    let default_agent_did = escape_graphql_string(&entry.default_agent_did);
    let runtime_state = escape_graphql_string(&entry.runtime_state);
    let last_seen = graphql_nullable_datetime_literal(&entry.last_seen);
    let now = escape_graphql_string(now);
    format!(
        r#"mutation {{
            upsert_NodeDirectoryEntry(
                filter: {{ directory_key: {{ _eq: "{directory_key}" }} }},
                add: {{
                    {publisher} directory_key: "{directory_key}",
                    node_did: "{node_did}",
                    source_did: "{source_did}",
                    display_name: "{display_name}",
                    agents: {agents},
                    agent_dids: {agent_dids},
                    default_agent_did: "{default_agent_did}",
                    runtime_state: "{runtime_state}",
                    last_seen: {last_seen},
                    updated_at: "{now}"
                }},
                update: {{
                    display_name: "{display_name}",
                    agents: {agents},
                    agent_dids: {agent_dids},
                    default_agent_did: "{default_agent_did}",
                    runtime_state: "{runtime_state}",
                    last_seen: {last_seen},
                    updated_at: "{now}"
                }}
            ) {{ _docID }}
        }}"#
    )
}

fn delete_directory_entry_mutation(source_did: &str, node_did: &str) -> String {
    let directory_key = escape_graphql_string(&directory_entry_key(source_did, node_did));
    format!(
        r#"mutation {{
            delete_NodeDirectoryEntry(filter: {{
                directory_key: {{ _eq: "{directory_key}" }}
            }}) {{ _docID }}
        }}"#
    )
}

fn graphql_nullable_datetime_literal(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        "null".to_string()
    } else {
        format!(r#""{}""#, escape_graphql_string(trimmed))
    }
}

#[derive(Deserialize)]
struct DirectoryRow {
    #[serde(default)]
    directory_key: Option<String>,
    node_did: Option<String>,
    #[serde(default)]
    source_did: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    agents: Option<Vec<String>>,
    #[serde(default)]
    agent_dids: Option<Vec<String>>,
    #[serde(default)]
    default_agent_did: Option<String>,
    #[serde(default)]
    runtime_state: Option<String>,
    #[serde(default)]
    last_seen: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_last_seen_quantizes_offset_and_subseconds_to_utc_seconds() {
        assert_eq!(
            canonicalize_last_seen("2026-07-23T18:30:55.5-05:00"),
            "2026-07-23T23:30:55Z"
        );
        assert_eq!(canonicalize_last_seen(""), "");
    }

    /// ACP-enabled fixture node signed by its own identity key. The directory
    /// schema binds the Household policy, which only an ACP-enabled node
    /// registers, so the plain `node_builder` fixture cannot host it.
    async fn acp_node(dir: &std::path::Path) -> Result<Arc<EmbeddedNode>> {
        use gents_store::identity::NodeIdentity;
        let key_path = dir.join("node.key");
        let identity = gents_store::identity::KeyIdentity::load_or_create(key_path.clone(), None)?;
        let signing_key = gents_store::identity::load_file_identity(&key_path)?.private_key_bytes();
        let node = Arc::new(
            EmbeddedNode::builder()
                .with_node_identity_did(identity.did())
                .with_signing_key(defra_node::SigningKey::Ed25519(signing_key))
                .with_node_acp_enabled()
                .build()
                .await?,
        );
        gents_store::test_support::acp_policies::install_identity_acp_policies(&node).await?;
        Ok(node)
    }

    use crate::test_support::doubles::FailingStore;
    use gents_lean_vocab::families::directory_publication_reconcile as family;

    fn entry_of(source: &str, node: &str) -> family::Entry {
        family::Entry {
            source: source.to_owned(),
            node: node.to_owned(),
        }
    }

    async fn reconcile_on_node(
        store: &GraphqlDirectoryStore,
        case_index: usize,
        input: &family::ReconcileInput,
    ) -> Result<family::ReconcileOutput> {
        let scope = |source: &str| format!("case-{case_index}:{source}");
        let scoped_input_source = scope(&input.source);
        for entry in &input.existing {
            let scoped_source = scope(&entry.source);
            let row = DirectoryEntry {
                directory_key: directory_entry_key(&scoped_source, &entry.node),
                source_did: scoped_source,
                node_did: entry.node.clone(),
                display_name: "previously published".into(),
                ..DirectoryEntry::default()
            };
            store.upsert_directory_entry(&row).await?;
        }
        let result = reconcile_directory_tick(store, &scoped_input_source).await?;
        let desired = result
            .upserted
            .iter()
            .chain(&result.refreshed)
            .map(|node| entry_of(&input.source, node))
            .collect();
        let mut listed: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for entry in &input.existing {
            if !listed.contains_key(entry.source.as_str()) {
                let keys = store
                    .list_directory_entries(&scope(&entry.source))
                    .await?
                    .into_keys()
                    .collect();
                listed.insert(entry.source.as_str(), keys);
            }
        }
        let remaining = input
            .existing
            .iter()
            .filter(|entry| listed[entry.source.as_str()].contains(&entry.node))
            .map(|entry| entry_of(&entry.source, &entry.node))
            .collect();
        assert_eq!(
            reconcile_directory_tick(store, &scoped_input_source).await?,
            DirectoryTickOutcome::default()
        );
        Ok(family::ReconcileOutput { desired, remaining })
    }

    async fn reconcile_with_failing_deletes(
        input: &family::ReconcileInput,
    ) -> family::ReconcileOutput {
        let store = FailingStore {
            entries: nuclei::sync::Mutex::new(
                input
                    .existing
                    .iter()
                    .map(|entry| {
                        (
                            entry.node.clone(),
                            DirectoryEntry {
                                node_did: entry.node.clone(),
                                source_did: entry.source.clone(),
                                ..DirectoryEntry::default()
                            },
                        )
                    })
                    .collect(),
            ),
            deleted: input.deleted.iter().cloned().collect(),
        };
        assert!(reconcile_directory_tick(&store, &input.source)
            .await
            .is_err());
        let present = store.entries.lock().await;
        let remaining = input
            .existing
            .iter()
            .filter(|entry| {
                present
                    .get(&entry.node)
                    .is_some_and(|row| row.source_did == entry.source)
            })
            .map(|entry| entry_of(&entry.source, &entry.node))
            .collect();
        family::ReconcileOutput {
            desired: Vec::new(),
            remaining,
        }
    }

    #[nuclei::test]
    async fn directory_reconciliation_matches_lean_publication_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let node = acp_node(dir.path()).await?;
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::NODE_DIRECTORY_ENTRY),
        )
        .await?;
        let store = GraphqlDirectoryStore::new(node.clone());
        for (case_index, case) in family::cases().into_iter().enumerate() {
            let input = &case.input;
            let every_owned_delete_succeeds = input
                .existing
                .iter()
                .filter(|entry| entry.source == input.source)
                .all(|entry| input.deleted.contains(&entry.node));
            let output = if every_owned_delete_succeeds {
                reconcile_on_node(&store, case_index, input).await?
            } else {
                reconcile_with_failing_deletes(input).await
            };
            case.check(output);
        }
        node.shutdown().await?;
        Ok(())
    }

    fn node(did: &str, name: &str) -> (String, String, String) {
        (did.to_string(), name.to_string(), String::new())
    }

    fn node_with_default(
        did: &str,
        name: &str,
        default_agent_did: &str,
    ) -> (String, String, String) {
        (
            did.to_string(),
            name.to_string(),
            default_agent_did.to_string(),
        )
    }

    #[test]
    fn derivation_projects_exactly_the_nodes() {
        let coder = AgentInfo {
            agent_did: "did:key:a:coder".to_string(),
            display_name: "Coder".to_string(),
        };
        let artist = AgentInfo {
            agent_did: "did:key:a:artist".to_string(),
            display_name: "Artist".to_string(),
        };

        let derived = derive_directory_entries(
            "did:key:home",
            &[
                node_with_default("did:key:a", "Amy", "did:key:a:coder"),
                node("did:key:b", "Bob"),
            ],
            &BTreeMap::from([("did:key:a".to_string(), vec![coder, artist])]),
            &BTreeMap::from([(
                "did:key:a".to_string(),
                ("running".to_string(), "2026-07-23T00:00:00Z".to_string()),
            )]),
        );
        assert_eq!(
            derived.keys().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from(["did:key:a".to_string(), "did:key:b".to_string()])
        );
        let a = &derived["did:key:a"];
        assert_eq!(a.source_did, "did:key:home");
        assert_eq!(a.display_name, "Amy");
        assert_eq!(a.agents, vec!["Artist".to_string(), "Coder".to_string()]);
        assert_eq!(
            a.agent_dids,
            vec![
                "did:key:a:artist".to_string(),
                "did:key:a:coder".to_string()
            ],
            "ids must stay index-aligned with display names"
        );
        assert_eq!(
            a.default_agent_did, "did:key:a:coder",
            "default_agent_did must copy through from the node"
        );
        assert_eq!(a.runtime_state, "running");

        let b = &derived["did:key:b"];
        assert!(b.agents.is_empty() && b.agent_dids.is_empty());
        assert_eq!(
            b.default_agent_did, "",
            "a node with no default agent must derive an empty default_agent_did"
        );
        assert_eq!(b.runtime_state, "");
    }

    #[nuclei::test]
    async fn directory_source_subscription_ignores_node_readiness_while_retracting_entries(
    ) -> Result<()> {
        assert_eq!(DIRECTORY_SOURCE_COLLECTIONS, ["Node", "Agent"]);
        let dir = tempfile::tempdir()?;
        let node = acp_node(dir.path()).await?;
        gents_store::schema::ensure_runtime_schemas(&node).await?;
        let node_collection_id = node
            .get_collection("Node")?
            .expect("Node schema installed")
            .collection_id;
        let mut subscription = gents_store::subscription_source::subscribe_collections(
            &node,
            DIRECTORY_SOURCE_COLLECTIONS,
        )?;
        let local = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            ::identity::Did::new(node.node_identity_did().expect("node did"))?,
        );
        local
            .write(
                "test.directory.node_readiness",
                r#"mutation { create_NodeReadiness(input: { node_did: "did:key:readiness", node_doc_id: "node-1", parent_linked: false, snapshot_json: "{}" }) { _docID } }"#,
            )
            .await?;
        assert!(
            matches!(subscription.try_recv(), Err(events::TryRecvError::Empty)),
            "NodeReadiness writes must not enqueue directory projection wakes"
        );
        local
            .write(
                "test.directory.node",
                r#"mutation { create_Node(input: { node_did: "did:key:node-wake" }) { _docID } }"#,
            )
            .await?;
        let batch = nuclei::time::timeout(std::time::Duration::from_secs(5), subscription.recv())
            .await
            .expect("Node write wakes directory subscription")
            .expect("subscription open");
        assert!(
            !batch.changes.is_empty()
                && batch
                    .changes
                    .iter()
                    .all(|change| change.collection_id == node_collection_id),
            "only Node changes should arrive: {batch:?}"
        );

        let store = GraphqlDirectoryStore::new(node.clone());
        let source_did = node.node_identity_did().expect("node did").to_string();
        let entry = DirectoryEntry {
            directory_key: directory_entry_key(&source_did, "did:key:stale"),
            node_did: "did:key:stale".into(),
            source_did: source_did.clone(),
            display_name: "stale".into(),
            ..DirectoryEntry::default()
        };
        store.upsert_directory_entry(&entry).await?;
        assert_eq!(store.list_directory_entries(&source_did).await?.len(), 1);
        let outcome = reconcile_directory_tick(&store, &source_did).await?;
        assert_eq!(
            outcome.retracted,
            BTreeSet::from(["did:key:stale".to_string()])
        );
        assert!(store.list_directory_entries(&source_did).await?.is_empty());

        node.shutdown().await?;
        Ok(())
    }
}
