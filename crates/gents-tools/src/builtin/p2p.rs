use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use defra_node::Node as EmbeddedNode;
use gents_p2p::p2p::observability::{observe_embedded_sync_status, P2pSyncStatusSnapshot};
use gents_p2p::p2p_reconcile::{
    enrollment_store::EnrollmentProjection,
    overlay_binding::{evaluate_overlay, CurrentAuthorization, OverlayInactive, OverlayRecord},
    templates::{admit_app_collections, AppCollectionAdmissionError, APP_COLLECTIONS_TEMPLATE},
    ActiveEnrollment, EmbeddedRemoteP2pAdmin, EnrollmentOfferIssuer, GraphqlEnrollmentStore,
    RemoteP2pAdmin,
};
use gents_protocol::enrollment::{AuthorizationLease, EnrollmentRenewalPolicy};
use gents_protocol::peer_schema::{AppCollectionRefusal, ReplicatedSchema};
use gents_protocol::tool_names::DB_TOOL_NAME;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::{
    escape_graphql_string, graphql_string_list_literal, validate_collection_identifier,
};
use gents_store::identity::NodeIdentity;

use crate::guided_failure::GuidedFailure;

const OVERLAY_SOURCE: &str = "engineer";

#[derive(Clone)]
pub struct P2pTool {
    node: Arc<EmbeddedNode>,
    identity: Option<Arc<dyn NodeIdentity>>,
    agent: Option<Arc<dyn NodeIdentity>>,
    mutate: bool,
    approver: Option<ConfigAccess>,
    /// The call this copy serves; [`Tool::call`] sets it on its own copy.
    envelope: gents_loop::tool::ToolCallEnvelope,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct P2pParams {
    pub argv: Vec<String>,
    #[serde(default)]
    pub options: Map<String, Value>,
}

const HELP_TOPICS: &[&str] = &["status", "network", "pairings", "enrollment", "scope"];

impl P2pParams {
    fn command(self) -> Result<(Vec<String>, Map<String, Value>)> {
        let mut argv = self.argv;
        let mut options = self.options;
        ensure!(
            !argv.is_empty(),
            guided("argv requires a P2P command", json!({"argv":["help"]}))
        );
        let is_help = argv.first().map(String::as_str) == Some("help")
            || argv.last().map(String::as_str) == Some("--help");
        let positional_key = if is_help {
            None
        } else {
            match (
                argv.first().map(String::as_str),
                argv.get(1).map(String::as_str),
                argv.len(),
            ) {
                (Some("network"), Some("get"), 3)
                | (Some("pairings"), Some("get" | "preview" | "apply" | "revoke"), 3) => {
                    Some("peer_id")
                }
                (Some("enrollment"), Some("approve" | "deny" | "revoke"), 3) => Some("request_id"),
                _ => None,
            }
        };
        if let Some(key) = positional_key {
            let value = argv.pop().expect("length checked above");
            match options.get(key) {
                None => {
                    options.insert(key.to_owned(), Value::String(value));
                }
                Some(existing) if existing.as_str() == Some(value.as_str()) => {}
                Some(_) => bail!(guided(
                    format!("{key} in argv conflicts with options.{key}; send one of them"),
                    json!({"argv":["help", argv[0]]})
                )),
            }
        }
        Ok((argv, options))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct P2pError {
    message: String,
    store_unavailable: bool,
}

impl P2pError {
    fn refusal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            store_unavailable: false,
        }
    }

    pub(crate) fn is_store_unavailable(&self) -> bool {
        self.store_unavailable
    }
}

#[derive(Serialize)]
struct Reply {
    outcome: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_call: Option<Value>,
    observations: Value,
}

#[derive(Clone)]
struct OverlayWrite {
    desired: Value,
    create_fields: String,
    update_fields: String,
    parent_node_doc_id: String,
}

impl P2pTool {
    pub fn new(
        node: Arc<EmbeddedNode>,
        identity: Option<Arc<dyn NodeIdentity>>,
        agent: Option<Arc<dyn NodeIdentity>>,
        mutate: bool,
    ) -> Self {
        Self {
            node,
            identity,
            agent,
            mutate,
            approver: None,
            envelope: gents_loop::tool::ToolCallEnvelope::default(),
        }
    }

    /// The selected Agent's own access: enrollment approval, denial and
    /// revocation check or grant Node administration as this actor, so ACP
    /// decides whether it may decide.
    pub fn with_approver(mut self, approver: ConfigAccess) -> Self {
        self.approver = Some(approver);
        self
    }

    pub(crate) fn mutates_enabled(&self) -> bool {
        self.mutate
    }

    fn actor(&self) -> Result<Arc<dyn NodeIdentity>> {
        let identity = self
            .identity
            .clone()
            .context("running node identity is unavailable")?;
        ensure!(
            self.node.node_identity_did() == Some(identity.did()),
            "P2P administration requires the running node DID"
        );
        if let Some(context) = crate::runtime_context::tool_runtime_context(&self.envelope) {
            ensure!(
                context.node_did.as_deref() == Some(identity.did()),
                "P2P tool node DID differs from the running request"
            );
        }
        Ok(identity)
    }

    async fn ensure_node_administrator(&self, node_actor: &dyn NodeIdentity) -> Result<()> {
        let standing_access = if let Some(approver) = self.approver.as_ref() {
            Some(approver.clone())
        } else if let Some(agent) = self.agent.as_ref() {
            // `node_actor` is the hosting Node DID (checked by `self.actor()`).
            // Any distinct calling Agent MUST hold ACP `nodes#administrator`.
            if agent.did() != node_actor.did() {
                Some(gents_store::config_client::ConfigAccess::local_as(
                    self.node.clone(),
                    identity::Did::new(agent.did())?,
                ))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(decider) = standing_access.as_ref() {
            let standing = gents_store::identity::EnrollmentStanding {
                decider,
                node: node_actor,
            };
            if gents_store::identity::verify_node_administrator_standing(&standing)
                .await
                .is_err()
            {
                let is_node_tier_agent = match self.agent.as_ref() {
                    Some(agent) if self.approver.is_none() => {
                        gents_store::identity::resolve_agent_tier(
                            &self.node,
                            node_actor.did(),
                            agent.did(),
                        )
                        .await
                        .is_ok_and(|tier| !tier.is_tenant_bounded())
                    }
                    _ => false,
                };
                ensure!(
                    is_node_tier_agent,
                    guided(
                        "p2p requires Node administrator standing; tenant-scoped agents cannot inspect or mutate node P2P state",
                        json!({"argv":["help","scope"]}),
                    )
                );
            }
        }
        Ok(())
    }

    fn require_mutation(&self) -> Result<()> {
        ensure!(
            self.mutate,
            guided(
                "P2P mutations are disabled by the tool grant; read-only actions still work",
                json!({"argv":["help","scope"]})
            )
        );
        Ok(())
    }

    fn pairing_agent(&self, runtime: &dyn NodeIdentity) -> Result<Arc<dyn NodeIdentity>> {
        let agent = self.agent.clone().with_context(|| guided(
            "pairing requires the running agent's own identity, and the Node identity must not stand in for it; run pairings from an agent session",
            json!({"argv":["help","scope"]}),
        ))?;
        ensure!(
            agent.did() != runtime.did(),
            guided(
                "pairing requires the running agent's own identity, not the Node identity",
                json!({"argv":["help","scope"]})
            )
        );
        if let Some(context) = crate::runtime_context::tool_runtime_context(&self.envelope) {
            ensure!(
                context.agent_did.as_deref() == Some(agent.did()),
                "P2P tool agent differs from the running request"
            );
        }
        Ok(agent)
    }

    async fn enrollment(&self, peer: &str, expected_did: Option<&str>) -> Result<ActiveEnrollment> {
        transport_peer(peer)?;
        let projection = GraphqlEnrollmentStore::new(self.node.clone(), self.actor()?)
            .load_projection()
            .await?;
        ensure!(
            projection.conflict.is_none(),
            "enrollment authority is conflicted"
        );
        let active = projection.active.into_iter().find(|entry| entry.request.candidate_peer == peer)
            .with_context(|| guided("peer has no current authorized enrollment in this node's network. A pairing applied here needs the peer to have joined this node: it ran enrollment request with this node's offer and this node approved it. Joining the peer's network does not count; pairing both ways needs each node enrolled in the other's network, so mint an offer here for the peer or have the peer apply its pairing toward this node", json!({"argv":["enrollment","pending"]})))?;
        ensure!(
            expected_did.is_none_or(|did| did == active.request.candidate_did),
            guided(
                "peer DID does not match signed enrollment",
                json!({"argv":["pairings","list"]})
            )
        );
        Ok(active)
    }

    async fn rows(
        &self,
        collection: &str,
        filter: Option<&str>,
        fields: &str,
    ) -> Result<Vec<Value>> {
        validate_collection_identifier(collection)?;
        let arguments = filter.map_or("limit: 50".to_owned(), |filter| {
            format!("filter: {filter}, limit: 50")
        });
        let access =
            ConfigAccess::local_as(self.node.clone(), identity::Did::new(self.actor()?.did())?);
        let result = access
            .execute(&format!("{{{collection}({arguments}) {{{fields}}}}}"))
            .await?;
        ensure!(
            result
                .get("errors")
                .is_none_or(|e| e.is_null() || e.as_array().is_some_and(Vec::is_empty)),
            "P2P document observation failed: {}",
            result["errors"]
        );
        result["data"][collection]
            .as_array()
            .cloned()
            .context("P2P response omitted documents")
    }

    async fn overlay(&self, peer: &str) -> Result<Option<Value>> {
        let rows = self
            .rows(
                "DataPlanePairingDesired",
                Some(&format!("{{peer_id: {{_eq: {}}}}}", quoted(peer))),
                "_docID peer_id node_did actor_did collections replicator_addresses template source enrollment_member_did enrollment_sequence enrollment_network_id",
            )
            .await?;
        ensure!(rows.len() <= 1, "ambiguous pairing document");
        Ok(rows.into_iter().next())
    }

    fn owned_overlay(row: &Value, agent: &dyn NodeIdentity) -> Result<()> {
        ensure!(
            row["actor_did"].as_str() == Some(agent.did())
                && row["source"].as_str() == Some(OVERLAY_SOURCE),
            guided(
                "pairing overlay is managed by another owner; do not change its policy",
                json!({"argv":["pairings","list"]})
            )
        );
        Ok(())
    }

    async fn mutate_overlay(
        &self,
        agent: Arc<dyn NodeIdentity>,
        peer: &str,
        write: Option<OverlayWrite>,
    ) -> Result<bool> {
        let peer = peer.to_owned();
        let access = ConfigAccess::local_managed_agent(
            self.node.clone(),
            identity::Did::new(agent.did())?,
            agent.as_ref(),
        )?;
        let agent_did = agent.did().to_owned();
        access
            .transact_write("tool.p2p.overlay", move |txn| {
                let peer = peer.clone();
                let write = write.clone();
                let agent_did = agent_did.clone();
                Box::pin(async move {
                    let response = txn
                        .execute(&format!(
                            "{{DataPlanePairingDesired(filter: {{peer_id: {{_eq: {}}}}}, limit: 2) {{_docID peer_id node_did actor_did collections replicator_addresses template source enrollment_member_did enrollment_sequence enrollment_network_id}}}}",
                            quoted(&peer)
                        ))
                        .await?;
                    let rows = response["data"]["DataPlanePairingDesired"]
                        .as_array()
                        .context("missing pairing documents")?;
                    ensure!(rows.len() <= 1, "ambiguous pairing document");
                    let before = rows.first();
                    if let Some(row) = before {
                        ensure!(
                            row["actor_did"].as_str() == Some(agent_did.as_str()),
                            "pairing overlay is managed by another owner; do not change its policy"
                        );
                    }
                    let unchanged = match (&write, before) {
                        (None, None) => true,
                        (Some(write), Some(before)) => write
                            .desired
                            .as_object()
                            .context("invalid desired pairing")?
                            .iter()
                            .all(|(key, value)| before.get(key) == Some(value)),
                        _ => false,
                    };
                    if unchanged {
                        return Ok::<_, anyhow::Error>(true);
                    }
                    match (write, before) {
                        (Some(write), Some(row)) => {
                            txn.execute(&format!(
                                "mutation {{update_DataPlanePairingDesired(filter: {{_docID: {{_eq: {}}}}}, input: {}) {{_docID}}}}",
                                quoted(row["_docID"].as_str().context("overlay identity missing")?),
                                write.update_fields
                            ))
                            .await?;
                        }
                        (Some(write), None) => {
                            let created = txn
                                .execute(&format!(
                                    "mutation {{create_DataPlanePairingDesired(input: {}) {{_docID}}}}",
                                    write.create_fields
                                ))
                                .await?;
                            let doc = gents_protocol::graphql::extract_mutation_doc_id(
                                &created,
                                "DataPlanePairingDesired",
                            )?;
                            txn.add_resource_relationship(
                                "DataPlanePairingDesired",
                                &doc,
                                "parent",
                                "nodes",
                                &write.parent_node_doc_id,
                            )
                            .await?;
                        }
                        (None, Some(row)) => {
                            txn.execute(&format!(
                                "mutation {{delete_DataPlanePairingDesired(filter: {{_docID: {{_eq: {}}}}}) {{_docID}}}}",
                                quoted(row["_docID"].as_str().context("overlay identity missing")?)
                            ))
                            .await?;
                        }
                        (None, None) => unreachable!("unchanged returns early"),
                    }
                    Ok::<_, anyhow::Error>(false)
                })
            })
            .await
    }

    async fn local_node_doc_id(&self, runtime: &dyn NodeIdentity) -> Result<String> {
        let rows = self
            .rows(
                "Node",
                Some(&format!("{{node_did: {{_eq: {}}}}}", quoted(runtime.did()))),
                "_docID",
            )
            .await?;
        rows.first()
            .and_then(|row| row["_docID"].as_str())
            .map(str::to_owned)
            .with_context(|| {
                guided(
                    "this node has no visible Node document",
                    json!({"argv":["status"]}),
                )
            })
    }

    async fn overlay_status(
        &self,
        runtime: &dyn NodeIdentity,
        projection: &EnrollmentProjection,
        row: &Value,
    ) -> std::result::Result<(), OverlayInactive> {
        let now = chrono::Utc::now();
        let current = row["peer_id"].as_str().and_then(|peer| {
            projection
                .active
                .iter()
                .find(|entry| {
                    entry.request.candidate_peer == peer
                        && gents_protocol::enrollment::authorization_lease_is_fresh_at(
                            &entry.revision.authorization_expires_at,
                            now,
                        )
                })
                .map(|entry| CurrentAuthorization {
                    network_id: entry.revision.network_id.clone(),
                    member_did: entry.request.candidate_did.clone(),
                    member_peer: entry.request.candidate_peer.clone(),
                    sequence: entry.revision.sequence,
                })
        });
        let record = OverlayRecord::from_row(row)
            .ok_or_else(|| OverlayInactive::Unverifiable("malformed overlay".into()))?;
        let reader = ConfigAccess::local_as(
            self.node.clone(),
            identity::Did::new(runtime.did())
                .map_err(|error| OverlayInactive::Unverifiable(error.to_string()))?,
        );
        evaluate_overlay(
            &reader,
            runtime.did(),
            Some(runtime),
            &record,
            current.as_ref(),
        )
        .await
    }

    async fn agent_reads_overlay(&self, doc_id: &str) -> bool {
        let Some(agent) = self.agent.as_ref() else {
            return false;
        };
        let Ok(did) = identity::Did::new(agent.did()) else {
            return false;
        };
        let Ok(access) = ConfigAccess::local_managed_agent(self.node.clone(), did, agent.as_ref())
        else {
            return false;
        };
        access
            .execute(&format!(
                "{{DataPlanePairingDesired(filter: {{_docID: {{_eq: {}}}}}) {{_docID}}}}",
                quoted(doc_id)
            ))
            .await
            .is_ok_and(|rows| {
                rows["data"]["DataPlanePairingDesired"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
            })
    }

    async fn checked_collections(
        &self,
        options: &Map<String, Value>,
    ) -> Result<(BTreeSet<String>, ReplicatedSchema)> {
        let collections: BTreeSet<String> =
            serde_json::from_value(options.get("collections").cloned().with_context(|| {
                guided(
                    "collections is required for pairings preview and pairings apply",
                    json!({"argv":["help","pairings"]}),
                )
            })?)
            .with_context(|| {
                guided(
                    "collections must be a list of application collection names",
                    json!({"argv":["help","pairings"]}),
                )
            })?;
        ensure!(
            !collections.is_empty(),
            guided(
                "collections must name application collections",
                json!({"argv":["help","pairings"]})
            )
        );
        ensure!(
            collections.len() <= 16,
            guided(
                "at most 16 application collections per pairing",
                json!({"argv":["help","pairings"]})
            )
        );
        for name in &collections {
            validate_collection_identifier(name)?;
        }
        match admit_app_collections(self.node.clone(), &collections).await {
            Ok(schema) => Ok((collections, schema)),
            Err(AppCollectionAdmissionError::Refused {
                collection,
                refusal: AppCollectionRefusal::Managed,
            }) => Err(guided(format!("{collection} is a Gents protocol, runtime or credential collection. Those are never replicated as application data, and no tool grant or document ACP changes that"), json!({"argv":["help","scope"]})).into()),
            Err(AppCollectionAdmissionError::Refused {
                collection,
                refusal: AppCollectionRefusal::PolicyProtected,
            }) => Err(guided(format!("{collection} has a document access policy, so it cannot be paired: each replica is owned by its signer on the peer and the policy's grants do not replicate, so only that signer could read it there. Pair a collection without @policy, or keep this one on its home node and read it through authenticated query"), json!({"argv":["help","pairings"]})).into()),
            Err(AppCollectionAdmissionError::Refused {
                collection,
                refusal: AppCollectionRefusal::View,
            }) => Err(guided(format!("{collection} is a view: it is derived from other collections and cannot carry its own document policy, so it is never paired. Pair the source collection if it has no policy"), json!({"argv":["help","pairings"]})).into()),
            Err(AppCollectionAdmissionError::NotRegistered { collection }) => Err(guided(format!("collection {collection} is not registered on this node; create it with db schema here and on the peer with the same collection definition"), json!({"argv":["help","pairings"]})).into()),
            Err(error) => Err(error.into()),
        }
    }

    async fn call_one(&self, argv: Vec<String>, options: Map<String, Value>) -> Result<Reply> {
        let words: Vec<_> = argv.iter().map(String::as_str).collect();
        if words.first() == Some(&"help") || words.last() == Some(&"--help") {
            ensure!(
                options.is_empty(),
                guided("help does not accept options", json!({"argv":["help"]}))
            );
            let resource = if words.as_slice() == ["--help"] {
                None
            } else if words[0] == "help" {
                ensure!(
                    words.len() <= 2,
                    guided("help accepts at most one topic", json!({"argv":["help"]}))
                );
                words.get(1).copied()
            } else {
                words.first().copied()
            };
            let mut outcome = json!({"help": help(resource, self.mutate)?});
            if resource == Some("scope") {
                outcome["grant"] = json!({"mutations":self.mutate});
            }
            return Ok(reply(outcome, None, Value::Null));
        }
        let actor = self.actor()?;
        self.ensure_node_administrator(actor.as_ref()).await?;
        let admin = EmbeddedRemoteP2pAdmin::new(self.node.clone());
        let options = &options;
        let allowed: &[&str] = match words.as_slice() {
            ["status"] | ["pairings", "list"] => &["details"],
            ["network", "list"] | ["enrollment", "pending" | "history"] => &[],
            ["enrollment", "offer"] => &["valid_for_secs"],
            ["pairings", "get"] => &["peer_id", "details"],
            ["network", "get"] => &["peer_id"],
            ["pairings", "preview" | "apply"] => &["peer_id", "peer_did", "collections"],
            ["pairings", "revoke"] => &["peer_id"],
            ["enrollment", "approve"] => &["request_id", "level", "agents", "lease_seconds"],
            ["enrollment", "renewal-policy"] => &["auto_renew", "lease_seconds"],
            ["enrollment", "deny" | "revoke"] => &["request_id"],
            ["enrollment", "request"] => &["offer_token", "name"],
            _ => {
                let resource = words.first().copied().filter(|word| {
                    matches!(*word, "status" | "network" | "pairings" | "enrollment")
                });
                let next = resource.map_or(
                    json!({"argv":["help"]}),
                    |resource| json!({"argv":["help",resource]}),
                );
                bail!(guided("unknown P2P command", next))
            }
        };
        ensure!(
            options.keys().all(|key| allowed.contains(&key.as_str())),
            guided(
                format!(
                    "unexpected option for command {:?}; accepted options: {allowed:?}",
                    words.join(" ")
                ),
                json!({"argv":["help",words[0]]})
            )
        );
        let text = |key: &str| {
            options
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .with_context(|| {
                    guided(
                        format!("{key} must be a nonempty string"),
                        json!({"argv":["help",words[0]]}),
                    )
                })
        };
        let details = options.get("details").map_or(Ok(false), |value| {
            value.as_bool().context("details must be true or false")
        })?;
        match words.as_slice() {
            ["status"] => {
                let peers = bounded_observation(admin.active_peers().await?);
                let addresses = bounded_observation(admin.peer_info().await?);
                let sync = observe_embedded_sync_status(&self.node).await;
                Ok(reply(
                    json!({"node_did":actor.did(),"connected_peers":peers,"listen_addresses":addresses}),
                    None,
                    sync_observations(sync, details)?,
                ))
            }
            ["network", "list"] => {
                let access =
                    ConfigAccess::local_as(self.node.clone(), identity::Did::new(actor.did())?);
                let mut peers = gents_p2p::operations::registry::list_registered_peers(
                    &access,
                    chrono::Utc::now(),
                )
                .await?;
                peers.truncate(50);
                Ok(reply(
                    json!({"peers":peers}),
                    None,
                    json!({"connected_peers":bounded_observation(admin.active_peers().await?),"limit":50}),
                ))
            }
            ["network", "get"] => {
                let peer = text("peer_id")?;
                transport_peer(peer)?;
                let peers = self
                    .rows(
                        "PeerRegistry",
                        Some(&format!("{{peer_id: {{_eq: {}}}}}", quoted(peer))),
                        "peer_id node_did display_name network_id addresses status updated_at",
                    )
                    .await?;
                let connected = admin.active_peers().await?.iter().any(|entry| {
                    entry == peer
                        || defra_node::defra_pinc::parse_public_peer_addr(entry)
                            .is_ok_and(|(id, _)| id.as_str() == peer)
                });
                Ok(reply(
                    json!({"peer_id":peer,"registered_peers":peers,"connected":connected}),
                    peers
                        .is_empty()
                        .then(|| json!({"argv":["p2p","network","list"]})),
                    Value::Null,
                ))
            }
            ["pairings", "list" | "get"] => {
                let peer = (words[1] == "get").then(|| text("peer_id")).transpose()?;
                if let Some(peer) = peer {
                    transport_peer(peer)?;
                }
                let filter = peer.map(|peer| format!("{{peer_id: {{_eq: {}}}}}", quoted(peer)));
                let desired = self
                    .rows(
                        "DataPlanePairingDesired",
                        filter.as_deref(),
                        "_docID peer_id node_did actor_did collections source template enrollment_member_did enrollment_sequence enrollment_network_id",
                    )
                    .await?;
                let applied = self
                    .rows(
                        "PeerPairingApplied",
                        filter.as_deref(),
                        "peer_id replicator_addresses",
                    )
                    .await?;
                let projection = GraphqlEnrollmentStore::new(self.node.clone(), actor.clone())
                    .load_projection()
                    .await?;
                let own = self.agent.as_ref().map(|agent| agent.did().to_owned());
                let mut visible = Vec::with_capacity(desired.len());
                for mut row in desired {
                    let mine = own.is_some() && row["actor_did"].as_str() == own.as_deref();
                    if !mine
                        && !self
                            .agent_reads_overlay(row["_docID"].as_str().unwrap_or_default())
                            .await
                    {
                        continue;
                    }
                    let status = self.overlay_status(actor.as_ref(), &projection, &row).await;
                    row["status"] = json!(if status.is_ok() { "active" } else { "inactive" });
                    if let (true, Err(reason)) = (mine, status) {
                        row["inactive_reason"] = json!(reason.code());
                        row["inactive_detail"] = json!(reason.to_string());
                    }
                    visible.push(row);
                }
                let desired = visible;
                let enrolled: Vec<_> = projection.active.iter()
                    .filter(|entry| peer.is_none_or(|peer| entry.request.candidate_peer == peer))
                    .take(50).map(|e| json!({"peer_id":e.request.candidate_peer,"peer_did":e.request.candidate_did,"request_id":e.request.request_id,"authorization_expires_at":e.revision.authorization_expires_at})).collect();
                let connected: Vec<_> = admin
                    .active_peers()
                    .await?
                    .into_iter()
                    .filter(|entry| peer.is_none_or(|peer| peer_reference_matches(entry, peer)))
                    .collect();
                let replicators: Vec<_> = admin
                    .list_replicators()
                    .await?
                    .into_iter()
                    .filter(|entry| {
                        peer.is_none_or(|peer| {
                            entry
                                .address
                                .as_deref()
                                .is_some_and(|address| peer_reference_matches(address, peer))
                                || entry
                                    .id
                                    .as_deref()
                                    .is_some_and(|id| peer_reference_matches(id, peer))
                        })
                    })
                    .collect();
                let replicators = if details {
                    bounded_observation(replicators)
                } else {
                    bounded_observation(replicators.into_iter().map(|entry| {
                        json!({"address":entry.address,"collection_count":entry.collections.len(),"filter_count":entry.filters.as_ref().map(|filters|filters.len())})
                    }).collect())
                };
                let details_call = match peer {
                    Some(peer) => {
                        json!({"argv":["p2p","pairings", words[1], peer],"options":{"details":true}})
                    }
                    None => json!({"argv":["p2p","pairings", words[1]],"options":{"details":true}}),
                };
                Ok(reply(
                    json!({"desired":desired,"applied":applied}),
                    None,
                    json!({"enrolled_peers":enrolled,"connected_peers":bounded_observation(connected),"replicators":replicators,"limit":50,"details_call":details_call}),
                ))
            }
            ["enrollment", "pending"] => {
                let projection = GraphqlEnrollmentStore::new(self.node.clone(), actor)
                    .load_projection()
                    .await?;
                let pending: Vec<_> = projection.pending.iter().take(50).map(|e| json!({"request_id":e.request.request_id,"peer_id":e.request.candidate_peer,"peer_did":e.request.candidate_did,"candidate_name":e.request.candidate_name,"network_id":e.request.network_id})).collect();
                Ok(reply(
                    json!({"pending":pending}),
                    None,
                    json!({"conflict":projection.conflict,"limit":50}),
                ))
            }
            ["enrollment", "offer"] => {
                self.require_mutation()?;
                gents_store::local::document_acp::ensure_enrollment(
                    &self.node,
                    gents_store::local::document_acp::EnrollmentRequest::Offer,
                )
                .await?;
                let projection = GraphqlEnrollmentStore::new(self.node.clone(), actor.clone())
                    .load_projection()
                    .await?;
                ensure!(
                    projection.conflict.is_none(),
                    "enrollment authority is conflicted"
                );
                let network_id = projection.network_id.context(
                    "this node has no enrollment Network; the running server creates it at startup",
                )?;
                let p2p = gents_store::node_access::operations(&self.node)
                    .context("P2P is not running on this node")?;
                let validity = options.get("valid_for_secs").map_or(
                    Ok(gents_p2p::p2p_reconcile::enrollment_offer::DEFAULT_OFFER_VALIDITY),
                    |value| {
                        value
                            .as_i64()
                            .map(chrono::Duration::seconds)
                            .context("valid_for_secs must be a whole number of seconds")
                    },
                )?;
                let did = actor.did().to_owned();
                let offer = EnrollmentOfferIssuer::new(
                    self.node.clone(),
                    actor,
                    p2p,
                    network_id,
                    did,
                    "client".into(),
                )
                .mint_valid_for(validity)
                .await?;
                Ok(reply(
                    json!({"offer_token":offer.token,"expires_at":offer.offer.expires_at,"peer_id":offer.offer.server_peer,"peer_did":offer.offer.admin_did}),
                    Some(json!({"argv":["p2p","enrollment","pending"]})),
                    json!({"joining_node_call":{"argv":["p2p","enrollment","request"]},"note":"pass outcome.offer_token as options.offer_token on the joining node"}),
                ))
            }
            ["enrollment", "history"] => {
                let runtime_did = identity::Did::new(actor.did())?;
                let projection = GraphqlEnrollmentStore::new(self.node.clone(), actor)
                    .load_projection()
                    .await?;
                let now = chrono::Utc::now();
                let mut history: Vec<_> = projection.pending.iter().map(|e| json!({"request_id":e.request.request_id,"state":"pending","peer_id":e.request.candidate_peer,"peer_did":e.request.candidate_did,"requested_at":e.request.issued_at,"request_expires_at":e.request.expires_at}))
                    .chain(projection.active.iter().map(|e| {
                        let lease = AuthorizationLease::at(&e.revision.authorization_expires_at, now);
                        json!({"request_id":e.request.request_id,"state":"approved","peer_id":e.request.candidate_peer,"peer_did":e.request.candidate_did,"requested_at":e.request.issued_at,"decided_at":e.decision.decided_at,"decided_by":e.decision.signer_did,"authorization_sequence":e.revision.sequence,"authorization_expires_at":e.revision.authorization_expires_at,"lease_state":lease.state,"lease_remaining_days":lease.remaining_days(),"renewal_due":lease.needs_renewal()})
                    }))
                    .chain(projection.denied.iter().map(|e| json!({"request_id":e.request.request_id,"state":"denied","peer_id":e.request.candidate_peer,"peer_did":e.request.candidate_did,"requested_at":e.request.issued_at,"decided_at":e.decision.decided_at,"decided_by":e.decision.signer_did})))
                    .chain(projection.revoked.iter().map(|e| json!({"request_id":e.request.request_id,"state":"revoked","peer_id":e.request.candidate_peer,"peer_did":e.request.candidate_did,"requested_at":e.request.issued_at,"decided_at":e.decision.decided_at,"decided_by":e.decision.signer_did,"revoked_at":e.revision.issued_at,"revoked_by":e.revision.signer_did})))
                    .collect();
                let latest = |entry: &Value| {
                    ["revoked_at", "decided_at", "requested_at"]
                        .iter()
                        .find_map(|key| entry[*key].as_str().map(str::to_owned))
                        .unwrap_or_default()
                };
                history.sort_by_key(|entry| std::cmp::Reverse(latest(entry)));
                let observed_count = history.len();
                history.truncate(50);
                let runtime = ConfigAccess::local_as(self.node.clone(), runtime_did);
                let decided: Vec<&str> = history
                    .iter()
                    .filter(|entry| matches!(entry["state"].as_str(), Some("approved" | "revoked")))
                    .filter_map(|entry| entry["request_id"].as_str())
                    .collect();
                let receipts = gents_store::identity::load_enrollment_grant_receipts_for_requests(
                    &runtime, &decided,
                )
                .await?;
                for entry in &mut history {
                    let Some(receipt) = entry["request_id"]
                        .as_str()
                        .and_then(|request_id| receipts.get(request_id))
                    else {
                        continue;
                    };
                    if entry["peer_did"] != receipt.member_did.as_str() {
                        tracing::warn!(
                            request_id = %receipt.request_id,
                            "an enrollment grant receipt names another member than its request; its level is not reported"
                        );
                        continue;
                    }
                    let level = receipt.level();
                    entry["level"] = json!(level.name());
                    if let gents_protocol::operations::p2p::EnrollmentLevel::Participant {
                        agents,
                    } = level
                    {
                        entry["agents"] = json!(agents);
                    }
                }
                Ok(reply(
                    json!({"history":history}),
                    None,
                    json!({"observed_count":observed_count,"limit":50,"request_conflicts":projection.request_conflicts,"conflict":projection.conflict,"omitted":"requests that expired undecided or that a later request from the same peer superseded"}),
                ))
            }
            ["enrollment", "request"] => {
                self.require_mutation()?;
                let name = match options.get("name") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(name)) if !name.trim().is_empty() => {
                        Some(name.trim().to_owned())
                    }
                    Some(_) => bail!(guided(
                        "name must be a nonempty string",
                        json!({"argv":["help","p2p"]})
                    )),
                };
                let request =
                    gents_p2p::p2p_reconcile::enrollment_candidate::request_enrollment_named(
                        &self.node,
                        actor.as_ref(),
                        text("offer_token")?,
                        name,
                    )
                    .await?;
                Ok(reply(
                    json!({"request_id":request.request_id,"state":"pending_approval","peer_id":request.server_peer,"peer_did":request.admin_did,"candidate_did":request.candidate_did,"candidate_peer":request.candidate_peer,"candidate_name":request.candidate_name,"expires_at":request.expires_at}),
                    None,
                    json!({"approve_on_peer":{"argv":["p2p","enrollment","approve",request.request_id],"options":{"level":"peer"}}}),
                ))
            }
            ["enrollment", "renewal-policy"] => {
                self.require_mutation()?;
                let enabled = options
                    .get("auto_renew")
                    .and_then(Value::as_bool)
                    .context("auto_renew must be true or false")?;
                let lease_seconds = options
                    .get("lease_seconds")
                    .map(|value| {
                        let lease = value
                            .as_u64()
                            .context("lease_seconds must be a positive whole number of seconds")?;
                        validate_approval_lease(lease)?;
                        Ok::<_, anyhow::Error>(lease)
                    })
                    .transpose()?;
                GraphqlEnrollmentStore::new(self.node.clone(), actor)
                    .set_renewal_policy(EnrollmentRenewalPolicy {
                        enabled,
                        lease_seconds,
                    })
                    .await?;
                Ok(reply(
                    json!({"auto_renew":enabled,"lease_seconds":lease_seconds}),
                    None,
                    Value::Null,
                ))
            }
            ["enrollment", operation @ ("approve" | "deny" | "revoke")] => {
                use gents_protocol::enrollment::EnrollmentOperatorAction;
                self.require_mutation()?;
                let store = GraphqlEnrollmentStore::new(self.node.clone(), actor.clone());
                let id = text("request_id")?;
                let decide = |action, lease_seconds| {
                    let (actor, store) = (actor.clone(), store.clone());
                    async move {
                        let command = gents_p2p::p2p_reconcile::sign_operator_command(
                            actor.as_ref(),
                            id,
                            action,
                            lease_seconds,
                        )
                        .await?;
                        gents_p2p::p2p_reconcile::decide_operator_command(
                            actor.as_ref(),
                            &self.node,
                            &store,
                            &command,
                        )
                        .await
                    }
                };
                let result = match *operation {
                    "approve" => {
                        let lease = options.get("lease_seconds").map_or(
                            Ok(gents_protocol::enrollment::DEFAULT_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS),
                            |value| {
                                let value = value.as_u64().context("lease_seconds must be a positive whole number of seconds")?;
                                validate_approval_lease(value)?;
                                Ok::<_, anyhow::Error>(value)
                            },
                        )?;
                        let level = approval_level(options)?;
                        async {
                        let request = store
                            .load_projection()
                            .await?
                            .pending_for_decision(id)?
                            .request
                            .clone();
                        let approver = self.approver.as_ref().context(
                            "enrollment approval grants access as the selected Agent, and this tool has no Agent identity",
                        )?;
                        let runtime = ConfigAccess::local_as(
                            self.node.clone(),
                            identity::Did::new(actor.did())?,
                        );
                        gents_store::identity::approve_enrollment(
                            gents_store::identity::EnrollmentApproval {
                                approver,
                                runtime: &runtime,
                                nac_owner: &runtime,
                                node: actor.as_ref(),
                                request: &request,
                                level: &level,
                                lease_seconds: Some(lease),
                                expected: None,
                            },
                            || async {
                                decide(EnrollmentOperatorAction::Approve, lease)
                                    .await
                                    .map_err(anyhow::Error::reallocate_into_boxed_dyn_error_without_backtrace)
                            },
                        )
                        .await
                        .map(|(_, decided)| decided)
                        .map_err(anyhow::Error::from)
                        }
                        .await
                    }
                    "deny" | "revoke" => {
                        let action = if *operation == "deny" {
                            EnrollmentOperatorAction::Deny
                        } else {
                            EnrollmentOperatorAction::Revoke
                        };
                        async {
                            let decider = self.approver.as_ref().context(
                                "enrollment decisions require Node administration as the selected Agent, and this tool has no Agent identity",
                            )?;
                            gents_store::identity::decide_enrollment(
                                gents_store::identity::EnrollmentStanding {
                                    decider,
                                    node: actor.as_ref(),
                                },
                                || async {
                                    decide(action, 0)
                                        .await
                                        .map_err(anyhow::Error::reallocate_into_boxed_dyn_error_without_backtrace)
                                },
                            )
                            .await
                            .map_err(anyhow::Error::from)
                        }
                        .await
                    }
                    _ => unreachable!(),
                }
                .map_err(|error| {
                    let reused = gents_p2p::p2p_reconcile::EnrollmentDecisionRefusal::in_chain(
                        error.as_ref(),
                    )
                    .is_some_and(|refusal| {
                        refusal.code()
                            == gents_protocol::enrollment::EnrollmentDecisionRefusalCode::ChallengeReused
                    });
                    if reused {
                        error.context(guided("an offer token is single use: two nodes requested with one offer, so both requests are refused. Each joining node needs its own fresh offer; mint one per node and have each re-request", json!({"argv":["enrollment","offer"]})))
                    } else {
                        error
                    }
                })?;
                Ok(reply(
                    json!({"request_id":result.request_id,"state":result.state,"delivery_pending":result.delivery_pending,"administration_removal_pending":result.administration_removal_pending,"decision_doc_id":result.decision_doc_id,"revision_doc_id":result.revision_doc_id}),
                    Some(json!({"argv":["p2p","enrollment","history"]})),
                    Value::Null,
                ))
            }
            ["pairings", operation @ ("preview" | "apply")] => {
                let peer = text("peer_id")?;
                let active = self.enrollment(peer, Some(text("peer_did")?)).await?;
                let (collections, local_schema) = self.checked_collections(options).await?;
                let agent = self.pairing_agent(actor.as_ref())?;
                let before = self.overlay(peer).await?;
                if let Some(row) = &before {
                    Self::owned_overlay(row, agent.as_ref())?;
                }
                let member = active.request.candidate_did.clone();
                let sequence = active.revision.sequence;
                let network = active.revision.network_id.clone();
                let desired = json!({"peer_id":peer,"node_did":actor.did(),"actor_did":agent.did(),"collections":collections,"replicator_addresses":[active.request.candidate_ticket],"template":APP_COLLECTIONS_TEMPLATE,"source":OVERLAY_SOURCE,"enrollment_member_did":member,"enrollment_sequence":sequence,"enrollment_network_id":network});
                if *operation == "preview" {
                    let exposure: Vec<_> = collections
                        .iter()
                        .map(|name| format!("{name} has no document access policy: every document in it, including ones written before this pairing, will be readable by every actor on the receiving node"))
                        .collect();
                    return Ok(reply(
                        json!({"proposed":desired,"receiver_exposure":exposure,"current":before,"local_schema":local_schema,"peer_schema_compatibility":"not_checked"}),
                        None,
                        json!({"enrollment_request_id":active.request.request_id}),
                    ));
                }
                self.require_mutation()?;
                let parent_node_doc_id = self.local_node_doc_id(actor.as_ref()).await?;
                let addresses =
                    graphql_string_list_literal([active.request.candidate_ticket.as_str()]);
                let names = graphql_string_list_literal(collections.iter().map(String::as_str));
                let write = OverlayWrite {
                    desired: desired.clone(),
                    create_fields: format!(
                        "{{peer_id: {}, node_did: {}, actor_did: {}, collections: {names}, replicator_addresses: {addresses}, template: {}, source: {}, enrollment_member_did: {}, enrollment_sequence: {sequence}, enrollment_network_id: {}}}",
                        quoted(peer),
                        quoted(actor.did()),
                        quoted(agent.did()),
                        quoted(APP_COLLECTIONS_TEMPLATE),
                        quoted(OVERLAY_SOURCE),
                        quoted(&member),
                        quoted(&network)
                    ),
                    update_fields: format!(
                        "{{collections: {names}, replicator_addresses: {addresses}, enrollment_member_did: {}, enrollment_sequence: {sequence}, enrollment_network_id: {}}}",
                        quoted(&member),
                        quoted(&network)
                    ),
                    parent_node_doc_id,
                };
                let unchanged = self.mutate_overlay(agent, peer, Some(write)).await?;
                Ok(reply(
                    json!({"desired":desired,"unchanged":unchanged,"applied":"observe_existing_reconciler","local_schema":local_schema,"peer_schema_compatibility":"not_checked"}),
                    Some(json!({"argv":["p2p","pairings","get",peer]})),
                    Value::Null,
                ))
            }
            ["pairings", "revoke"] => {
                self.require_mutation()?;
                let peer = text("peer_id")?;
                let agent = self.pairing_agent(actor.as_ref())?;
                if let Some(row) = self.overlay(peer).await? {
                    Self::owned_overlay(&row, agent.as_ref())?;
                }
                let unchanged = self.mutate_overlay(agent, peer, None).await?;
                Ok(reply(
                    json!({"managed_overlay_removed":peer,"unchanged":unchanged}),
                    Some(json!({"argv":["p2p","pairings","get",peer]})),
                    Value::Null,
                ))
            }
            _ => unreachable!(),
        }
    }
}

fn approval_level(
    options: &Map<String, Value>,
) -> Result<gents_protocol::operations::p2p::EnrollmentLevel> {
    let next = json!({"argv":["help","enrollment"]});
    let agents = match options.get("agents") {
        None | Some(Value::Null) => Vec::new(),
        Some(agents) => serde_json::from_value(agents.clone())
            .map_err(|_| guided("agents must be a list of Agent DIDs or names", next.clone()))?,
    };
    let level = match options.get("level") {
        None | Some(Value::Null) => None,
        Some(level) => Some(
            level
                .as_str()
                .ok_or_else(|| guided("level must be a string", next.clone()))?,
        ),
    };
    Ok(
        gents_protocol::operations::p2p::EnrollmentLevel::named(level, agents)
            .map_err(|refusal| guided(refusal.to_string(), next))?,
    )
}

fn validate_approval_lease(seconds: u64) -> Result<()> {
    gents_protocol::enrollment::validate_approval_lease_seconds(seconds)?;
    Ok(())
}

fn peer_reference_matches(reference: &str, peer: &str) -> bool {
    reference == peer
        || defra_node::defra_pinc::parse_public_peer_addr(reference)
            .is_ok_and(|(id, _)| id.as_str() == peer)
}

fn prefix_p2p_call(call: &mut Value) {
    let Some(argv) = call.get_mut("argv").and_then(Value::as_array_mut) else {
        return;
    };
    let first = argv.first().and_then(Value::as_str);
    let second = argv.get(1).and_then(Value::as_str);
    match (first, second) {
        (Some("p2p"), _) | (Some("help"), Some("p2p")) => {}
        (Some("help"), _) => argv.insert(1, Value::String("p2p".to_owned())),
        _ => argv.insert(0, Value::String("p2p".to_owned())),
    }
}

fn guided(reason: impl Into<String>, mut call: Value) -> GuidedFailure {
    prefix_p2p_call(&mut call);
    GuidedFailure::new(DB_TOOL_NAME, reason, call)
}

fn transport_peer(peer: &str) -> Result<()> {
    defra_p2p_adapter::TransportPeerId::new(peer.to_owned())
        .map_err(anyhow::Error::msg)
        .with_context(|| {
            guided(
                "invalid transport peer ID",
                json!({"argv":["network","list"]}),
            )
        })?;
    Ok(())
}

fn quoted(value: &str) -> String {
    format!("\"{}\"", escape_graphql_string(value))
}
fn reply(outcome: Value, next_call: Option<Value>, observations: Value) -> Reply {
    Reply {
        outcome,
        next_call,
        observations,
    }
}

pub(crate) fn help_reply(
    resource: Option<&str>,
    mutate: bool,
) -> std::result::Result<String, P2pError> {
    let page = help(resource, mutate).map_err(|error| {
        P2pError::refusal(format!(
            "{:#}",
            GuidedFailure::or_call(DB_TOOL_NAME, json!({"argv":["help","p2p"]}), error)
        ))
    })?;
    let mut outcome = json!({"help": page});
    if resource == Some("scope") {
        outcome["grant"] = json!({"mutations": mutate});
    }
    serde_json::to_string(&reply(outcome, None, Value::Null))
        .map_err(|error| P2pError::refusal(error.to_string()))
}

fn help(resource: Option<&str>, mutate: bool) -> Result<&'static str> {
    Ok(match resource {
        None => {
            if mutate {
                "Commands (prefix argv with \"p2p\"): [\"p2p\",\"status\"] (options: details?); [\"p2p\",\"network\",\"list\"]; [\"p2p\",\"network\",\"get\",PEER_ID]; [\"p2p\",\"pairings\",\"list\"] (options: details?); [\"p2p\",\"pairings\",\"get\",PEER_ID] (options: details?); [\"p2p\",\"pairings\",\"preview\"|\"apply\",PEER_ID] (options: peer_did, collections); [\"p2p\",\"pairings\",\"revoke\",PEER_ID]; [\"p2p\",\"enrollment\",\"offer\"] (options: valid_for_secs?); [\"p2p\",\"enrollment\",\"request\"] (options: offer_token, name?); [\"p2p\",\"enrollment\",\"pending\"]; [\"p2p\",\"enrollment\",\"approve\",REQUEST_ID] (options: level, agents?, lease_seconds?); [\"p2p\",\"enrollment\",\"deny\"|\"revoke\",REQUEST_ID]; [\"p2p\",\"enrollment\",\"renewal-policy\"] (options: auto_renew, lease_seconds?); [\"p2p\",\"enrollment\",\"history\"]. Call [\"help\",\"p2p\",TOPIC] for status, network, pairings, enrollment or scope. Identity comes from the running node and its agent. Mutation grants are explicit."
            } else {
                "Commands (prefix argv with \"p2p\"): [\"p2p\",\"status\"] (options: details?); [\"p2p\",\"network\",\"list\"]; [\"p2p\",\"network\",\"get\",PEER_ID]; [\"p2p\",\"pairings\",\"list\"] (options: details?); [\"p2p\",\"pairings\",\"get\",PEER_ID] (options: details?); [\"p2p\",\"pairings\",\"preview\",PEER_ID] (options: peer_did, collections); [\"p2p\",\"enrollment\",\"pending\"]; [\"p2p\",\"enrollment\",\"history\"]. Call [\"help\",\"p2p\",TOPIC] for status, network, pairings, enrollment or scope. Identity comes from the running node and its agent. P2P mutations are not granted on this agent."
            }
        }
        Some("status" | "network") => "[\"p2p\",\"status\"] returns this node's node_did, native connected peer references (raw IDs or transport addresses) and native sync facts; pass options.details=true for native diagnostic counters. [\"p2p\",\"network\",\"list\"] lists up to 50 registered peers with exact DIDs and addresses; online means the peer reports online and its heartbeat is fresh, paired means this node pairs with it. [\"p2p\",\"network\",\"get\",PEER_ID] (or options.peer_id) validates the transport peer ID (hex) and returns its registry record plus observed connection. A registry entry is discovery, not enrollment authority or current connectivity; network get's connected field is the observed transport connection.",
        Some("pairings") => {
            if mutate {
                "Pairing replicates application collections from this node to one enrolled peer on this node's own initiative. Enrollment never starts it. Fields: peer_id (transport hex ID in argv[3] or options.peer_id), peer_did (remote node's DID from pairings list enrolled_peers), collections (1-16 application collection names, e.g. [\"DeploymentNote\"]), details (bool, adds native replicator filters). Recipe: the peer joins this node ([\"p2p\",\"enrollment\",\"offer\"], [\"p2p\",\"enrollment\",\"request\"], [\"p2p\",\"enrollment\",\"approve\",REQUEST_ID]), both nodes hold the same collection definition, then this node calls {\"argv\":[\"p2p\",\"pairings\",\"preview\",PEER_ID],\"options\":{\"peer_did\":\"...\",\"collections\":[\"...\"]}}, then {\"argv\":[\"p2p\",\"pairings\",\"apply\",PEER_ID],\"options\":{...}}, then {\"argv\":[\"p2p\",\"pairings\",\"get\",PEER_ID]} to confirm the replicator. pairings apply replicates this node's documents in those collections toward that peer, including documents written before the opt-in, and only in that direction; for data to flow both ways, the peer must apply its own pairing toward this node, which needs this node enrolled in the peer's network the same way. [\"p2p\",\"pairings\",\"revoke\",PEER_ID] deletes this agent's overlay and stops new data; documents already delivered stay on the peer. A pairing is bound to the peer's enrollment when applied: a lease renewal keeps it, but revocation or expiry ends it for good, and a later enrollment needs pairings apply again. It also stops while its agent is disabled or loses P2P mutation, and the node's user can remove any pairing. pairings list and pairings get report each of this agent's pairings with status and inactive_reason; another actor's pairing appears only if this agent may read it, as active or inactive. Collections must exist here, have no document policy and not be views. Gents protocol, runtime and credential collections are always refused. Collections with @policy are refused because a replica on the peer is owned by its signer and the policy's grants do not replicate; only that signer could read it there. Preview reports local schema identities but does not check the peer. On the peer, paired documents are untrusted content: in a collection without a policy every local actor can read them, a matching document ID merges into the peer's own document, and its triggers fire. pairings list and pairings get show desired, applied, enrolled and connected separately. An overlay another agent owns is not changed. The desired document is not proof of a live route; confirm with pairings get, then a read on the peer."
            } else {
                "Pairing replicates application collections from this node to an enrolled peer when explicitly enabled. Enrollment never starts it. Read-only pairing commands: [\"p2p\",\"pairings\",\"list\"] (options: details?), [\"p2p\",\"pairings\",\"get\",PEER_ID] (or options.peer_id; options: details?, boolean to add native replicator filters), and [\"p2p\",\"pairings\",\"preview\",PEER_ID] (options: peer_did, collections). pairings list and pairings get show desired, applied, enrolled and connected separately and report each visible pairing's status and inactive_reason. This agent is read-only for P2P (mutations are disabled)."
            }
        }
        Some("enrollment") => {
            if mutate {
                "Joining: the approving node runs {\"argv\":[\"p2p\",\"enrollment\",\"offer\"]} (optional options.valid_for_secs 1..=86400, default 3600) and hands offer_token to the joining node, which runs {\"argv\":[\"p2p\",\"enrollment\",\"request\"],\"options\":{\"offer_token\":\"...\"}} (optional options.name: the display name shown to the approver); the approver then finds it with {\"argv\":[\"p2p\",\"enrollment\",\"pending\"]} and approves it with {\"argv\":[\"p2p\",\"enrollment\",\"approve\",REQUEST_ID],\"options\":{\"level\":\"participant\"}} (or options.request_id; options.level is required and names what the member may do: \"peer\" admits the member to this node's network with no Agent and no access to this node (application data replication is separate: see pairings); \"participant\" also lets it start sessions with this node's Agents and use those sessions; \"operator\" lets it administer this node. options.agents lists the Agents a participant may use, by DID or name; without it, every enabled Agent that neither administers this node nor reaches one that does. Choose peer for a node that only joins the network, participant for one whose User talks to this node's Agents, and operator only when asked for an administrator; a member is widened by approving a new request at the wider level and narrowed only after a revoke; optional options.lease_seconds 1..=7776000, default 30 days). Offers are single use: give each joining node its own offer, because requests from two nodes made with one offer are both refused. [\"p2p\",\"enrollment\",\"deny\",REQUEST_ID] signs a refusal of a pending request; [\"p2p\",\"enrollment\",\"revoke\",REQUEST_ID] ends an approved one. Approval first grants the requester that level under your own Agent identity; deny and revoke check the same Node administration standing under your own Agent identity; DefraDB refuses the decision unless you administer this Node, and then nothing changes. Approval admits the peer to this node's network and materializes its enrollment route, so approve only a request you were asked to approve whose peer_did you checked. Enrollment is one-way: approval enrolls the requester in this node's network, not this node in the requester's. Enrollment in both directions needs each node enrolled in the other's network, through a second offer, request and approval the other way. Do not invent a DID or substitute an unsigned enrollment document. [\"p2p\",\"enrollment\",\"history\"] lists up to 50 current pending, approved, denied and revoked requests, newest first, with decision times and signers, and for an approved or revoked request this node granted, its level (and agents, a participant's Agent documents); requests that expired undecided or were superseded by the same peer's later request are omitted. Approved entries carry lease_state, lease_remaining_days and renewal_due, which turns true inside the last 7 days of the lease. Automatic renewal is off by default. {\"argv\":[\"p2p\",\"enrollment\",\"renewal-policy\"],\"options\":{\"auto_renew\":true,\"lease_seconds\"?:N}} sets auto_renew (bool) and an optional maximum lease_seconds (1..=7776000; omit to retain current) for this network; disabling it immediately stops automatic approvals. Renewal is re-enrollment before expiry: the same calls with a fresh offer, request and approval for the same peer; the approval takes the peer's next authorization sequence and supersedes the old generation in place, so the peer's enrollment route stays. After expiry the peer's routes and remote requests stop until it re-enrolls. Approval replicates no application data; pairings is a separate opt-in, and a pairing ends with the enrollment it was applied under: re-enrolling restores only the discovery route."
            } else {
                "Read-only enrollment commands: [\"p2p\",\"enrollment\",\"pending\"] lists pending requests awaiting a decision, and [\"p2p\",\"enrollment\",\"history\"] lists up to 50 current pending, approved, denied and revoked requests newest first with decision times, signers, granted level, lease_state, lease_remaining_days and renewal_due. This agent is read-only for P2P (mutations are disabled)."
            }
        }
        Some("scope") => "P2P carries discovery and enrollment documents, plus application collections an Agent of this node has explicitly paired toward an enrolled peer. Enrollment alone starts no application sync, and a pairing is refused unless the Agent applying it holds the P2P mutation grant. Gents protocol, runtime and credential collections, views and collections with a document policy are never paired, whatever tool grants or document ACP say. Pairing writes an overlay owned by this agent's own DID; only that agent may change it, and the node's administration may delete it. The Node identity is never used in its place. Everything else stays on its home node; read it through db query. Enrollment is a separate signed authority, and mutation authority gates offers, requests, decisions and pairings.",
        Some(resource) => bail!(guided(format!("unknown P2P help topic {resource:?}; topics: {HELP_TOPICS:?}"), json!({"argv":["help"]}))),
    })
}

impl P2pTool {
    pub async fn call_p2p(
        &self,
        args: P2pParams,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> std::result::Result<String, P2pError> {
        let tool = Self {
            envelope: context.clone(),
            ..self.clone()
        };
        let (argv, options) = args
            .command()
            .map_err(|error| P2pError::refusal(format!("{error:#}")))?;
        if argv.len() > 4 || serde_json::to_vec(&options).map_or(true, |bytes| bytes.len() > 16_384)
        {
            return Err(P2pError::refusal(
                guided(
                    "P2P call exceeds bounded parameters",
                    json!({"argv":["help"]}),
                )
                .to_string(),
            ));
        }
        let result = tool.call_one(argv, options).await.map_err(|error| {
            let store_unavailable =
                gents_store::config_client::is_transient_store_failure_in(error.as_ref());
            P2pError {
                message: format!(
                    "{:#}",
                    GuidedFailure::or_call(DB_TOOL_NAME, json!({"argv":["help","p2p"]}), error)
                ),
                store_unavailable,
            }
        })?;
        serde_json::to_string(&result).map_err(|error| P2pError::refusal(error.to_string()))
    }
}

fn sync_observations(sync: Result<P2pSyncStatusSnapshot>, details: bool) -> Result<Value> {
    let mut sync = match sync {
        Ok(sync) => sync,
        Err(error) => {
            return Ok(json!({"sync":null,"sync_unavailable":format!("{error:#}")}));
        }
    };
    if details {
        let observed_backlog_peers = sync.push_backlog.per_peer.len();
        sync.push_backlog.per_peer.truncate(50);
        return Ok(
            json!({"sync":sync,"observed_backlog_peers":observed_backlog_peers,"peer_limit":50}),
        );
    }
    let backlog = &sync.push_backlog;
    Ok(json!({
        "sync": {
            "pending_dags": sync.pending_dags,
            "next_pending_retry_in_ms": sync.next_pending_retry_in_ms,
            "push_backlog": {
                "active_jobs": backlog.active_jobs,
                "queued_items": backlog.queued_items,
                "failed_total": backlog.failed_total,
            },
        },
        "details_call": {"argv":["p2p","status"],"options":{"details":true}},
    }))
}

fn bounded_observation<T>(mut items: Vec<T>) -> Value
where
    T: Serialize,
{
    let observed_count = items.len();
    items.truncate(50);
    json!({"items":items,"observed_count":observed_count,"limit":50})
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_p2p::p2p::observability::{JsonP2pSyncStatusAdapter, P2pSyncStatusAdapter};

    #[test]
    fn a_newer_sync_status_keeps_its_counters_in_both_views() {
        let mut wire = serde_json::to_value(P2pSyncStatusSnapshot::default()).unwrap();
        wire["pending_dags"] = json!(3);
        wire["future_counter"] = json!(5);
        let adapted = || Ok(JsonP2pSyncStatusAdapter.adapt(&wire)?);

        let brief = sync_observations(adapted(), false).unwrap();
        assert_eq!(brief["sync"]["pending_dags"], 3);
        assert_eq!(brief["sync"]["push_backlog"]["queued_items"], 0);
        let detailed = sync_observations(adapted(), true).unwrap();
        assert_eq!(detailed["sync"]["pending_dags"], 3);
        assert_eq!(
            detailed["sync"]["unrecognized_fields"],
            json!(["future_counter"])
        );
    }

    #[test]
    fn an_undecodable_sync_status_is_reported_unavailable_not_zero() {
        let mut wire = serde_json::to_value(P2pSyncStatusSnapshot::default()).unwrap();
        wire["pending_dags"] = json!("3");

        for details in [false, true] {
            let sync = JsonP2pSyncStatusAdapter.adapt(&wire).map_err(Into::into);
            let observed = sync_observations(sync, details).unwrap();
            assert_eq!(observed["sync"], Value::Null);
            assert!(observed["sync_unavailable"]
                .as_str()
                .unwrap()
                .contains("expected usize"));
        }
    }

    #[test]
    fn three_word_help_commands_keep_help_flag_instead_of_consuming_positional_id() {
        for (argv, topic) in [
            (vec!["pairings", "apply", "--help"], "pairings"),
            (vec!["network", "get", "--help"], "network"),
            (vec!["enrollment", "approve", "--help"], "enrollment"),
        ] {
            let params = P2pParams {
                argv: argv.iter().map(|word| (*word).to_owned()).collect(),
                options: Map::new(),
            };
            let (parsed_argv, parsed_options) = params.command().unwrap();
            assert_eq!(parsed_argv, argv);
            assert!(parsed_options.is_empty());
            assert!(help(Some(topic), false).is_ok());
            assert!(help(Some(topic), true).is_ok());
        }

        let err = help(Some("bogus"), false).unwrap_err().to_string();
        assert!(
            err.contains(r#"{"argv":["help","p2p"]}"#),
            "unexpected error: {err}"
        );
    }
}
