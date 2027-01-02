use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use defra_node::Node as EmbeddedNode;
use gents_p2p::operations::peers::{
    enrolled_members, enrollment_members, network_peers, own_peer_id, pairings,
};
use gents_p2p::operations::replication::{
    add_peer_collections, peer_replications, remove_peer_collections, PeerReplication,
};
use gents_p2p::p2p::observability::{observe_embedded_sync_status, P2pSyncStatusSnapshot};
use gents_p2p::p2p_reconcile::{
    collections::{admit_app_collections, AppCollectionAdmissionError},
    peer_admission::transport_entry_names_peer,
    EmbeddedRemoteP2pAdmin, EnrollmentOfferIssuer, EnrollmentProjection, FilterPredicate,
    GraphqlEnrollmentStore, PairingFilters, RemoteP2pAdmin,
};
use gents_protocol::document_query::Rendered;
use gents_protocol::enrollment::{AuthorizationLease, EnrollmentRenewalPolicy};
use gents_protocol::operations::p2p::EnrolledMember;
use gents_protocol::peer_schema::{AppCollectionRefusal, ReplicatedSchema};
use gents_protocol::tool_names::DB_TOOL_NAME;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::validate_collection_identifier;
use gents_store::identity::NodeIdentity;

use crate::guided_failure::GuidedFailure;

mod replication;

use replication::{Facts, Refusal, Verb};

const MAX_COLLECTIONS: usize = 16;
const MAX_VERSION_IDS: usize = 64;
const ACKNOWLEDGEMENT_SAMPLE: usize = 50;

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

const HELP_TOPICS: &[&str] = &[
    "status",
    "network",
    "collections",
    "schema",
    "pairings",
    "enrollment",
    "scope",
];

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
                (Some("network" | "pairings"), Some("get"), 3)
                | (Some("collections"), Some("add" | "remove" | "list"), 3) => Some("peer_id"),
                (Some("collections"), Some("pull"), 3) => Some("collection"),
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
                bail!(guided(
                    "p2p requires Node administrator standing; this agent does not administer the node, so it cannot inspect or mutate node P2P state",
                    json!({"argv":["help","scope"]}),
                ));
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

    async fn enrollment(&self, actor: &Arc<dyn NodeIdentity>) -> Result<EnrollmentProjection> {
        GraphqlEnrollmentStore::new(self.node.clone(), actor.clone())
            .load_projection()
            .await
    }

    /// The peer's fresh enrollment in this node's network.
    async fn enrolled_peer(
        &self,
        admin: &EmbeddedRemoteP2pAdmin,
        actor: &Arc<dyn NodeIdentity>,
        peer: &str,
    ) -> Result<Option<EnrolledMember>> {
        let projection = self.enrollment(actor).await?;
        ensure!(
            projection.conflict.is_none(),
            "enrollment authority is conflicted"
        );
        let own = own_peer_id(admin).await?;
        Ok(
            enrolled_members(&projection, own.as_deref(), chrono::Utc::now())
                .into_iter()
                .find(|member| member.candidate_peer == peer),
        )
    }

    fn admit(
        &self,
        verb: Verb,
        standing: Result<()>,
        member: Option<&EnrolledMember>,
    ) -> Result<()> {
        let facts = Facts {
            mutate: self.mutate,
            administrator: standing.is_ok(),
            enrolled: member.is_some(),
            route_applied: member.is_some_and(|member| member.admitted),
        };
        match replication::decide(verb, facts) {
            None => Ok(()),
            Some(Refusal::NotAdministrator) => standing,
            Some(Refusal::MutationNotGranted) => self.require_mutation(),
            Some(Refusal::PeerNotEnrolled) => bail!(guided(
                "peer has no current enrollment in this node's network, and collections replicate only to an enrolled peer. The peer joins with this node's offer (enrollment offer here, enrollment request on the peer, enrollment approve here)",
                json!({"argv":["enrollment","history"]})
            )),
            Some(Refusal::RouteNotApplied) => bail!(guided(
                "the peer is enrolled but has no route receipt yet: this node has not admitted and reached it for its current enrollment. The node dials enrolled peers itself, so check that the peer is running; once pairings list shows it admitted, run this call again",
                json!({"argv":["pairings","list"]})
            )),
        }
    }

    async fn sampled_documents(&self, collection: &str) -> Result<Vec<String>> {
        validate_collection_identifier(collection)?;
        let access =
            ConfigAccess::local_as(self.node.clone(), identity::Did::new(self.actor()?.did())?);
        let sample = Rendered {
            document: format!("query($limit: Int) {{ {collection}(limit: $limit) {{ _docID }} }}"),
            variables: json!({ "limit": ACKNOWLEDGEMENT_SAMPLE }),
        };
        let result = access.read(&sample).await?;
        ensure!(
            result
                .get("errors")
                .is_none_or(|e| e.is_null() || e.as_array().is_some_and(Vec::is_empty)),
            "P2P document observation failed: {}",
            result["errors"]
        );
        Ok(result["data"][collection]
            .as_array()
            .context("P2P response omitted documents")?
            .iter()
            .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
            .collect())
    }

    fn named_collections(options: &Map<String, Value>) -> Result<BTreeSet<String>> {
        let next = || json!({"argv":["help","collections"]});
        let collections: BTreeSet<String> = serde_json::from_value(
            options
                .get("collections")
                .cloned()
                .with_context(|| guided("collections is required", next()))?,
        )
        .with_context(|| guided("collections must be a list of collection names", next()))?;
        ensure!(
            !collections.is_empty() && collections.len() <= MAX_COLLECTIONS,
            guided(
                format!("collections must name 1 to {MAX_COLLECTIONS} application collections"),
                next()
            )
        );
        for name in &collections {
            validate_collection_identifier(name)?;
        }
        Ok(collections)
    }

    async fn admitted_collections(
        &self,
        collections: &BTreeSet<String>,
    ) -> Result<ReplicatedSchema> {
        let next = || json!({"argv":["help","collections"]});
        match admit_app_collections(self.node.clone(), collections).await {
            Ok(schema) => Ok(schema),
            Err(AppCollectionAdmissionError::Refused {
                collection,
                refusal: AppCollectionRefusal::Managed,
            }) => Err(guided(format!("{collection} is a Gents protocol, runtime or credential collection, which never replicates as application data, whatever a tool grant or document ACP says. Name an application collection"), json!({"argv":["help","scope"]})).into()),
            Err(AppCollectionAdmissionError::Refused {
                collection,
                refusal: AppCollectionRefusal::View,
            }) => Err(guided(format!("{collection} is a view: it is derived from other collections and holds no documents of its own. Replicate its source collection instead"), next()).into()),
            Err(AppCollectionAdmissionError::NotRegistered { collection }) => Err(guided(format!("collection {collection} is not registered on this node; create it with db schema here and on the peer with the same definition"), next()).into()),
            Err(error) => Err(error.into()),
        }
    }

    fn collection_filters(
        options: &Map<String, Value>,
        collections: &BTreeSet<String>,
    ) -> Result<PairingFilters> {
        let next = || json!({"argv":["help","collections"]});
        let Some(filter) = options.get("filter").filter(|filter| !filter.is_null()) else {
            return Ok(PairingFilters::new());
        };
        let by_collection = filter.as_object().with_context(|| {
            guided(
                "filter must be an object from collection name to filter conditions",
                next(),
            )
        })?;
        by_collection
            .iter()
            .map(|(collection, conditions)| {
                ensure!(
                    collections.contains(collection),
                    guided(
                        format!("filter names {collection}, which is not in collections"),
                        next()
                    )
                );
                let conditions = conditions
                    .as_object()
                    .filter(|conditions| !conditions.is_empty())
                    .with_context(|| {
                        guided(
                            format!("filter for {collection} must be a nonempty object of field conditions, such as {{\"status\":{{\"_eq\":\"published\"}}}}"),
                            next(),
                        )
                    })?;
                Ok((
                    collection.clone(),
                    FilterPredicate::Predicate(conditions.clone()),
                ))
            })
            .collect()
    }

    async fn acknowledgements(
        &self,
        admin: &EmbeddedRemoteP2pAdmin,
        replication: &PeerReplication,
    ) -> Vec<Value> {
        let mut observed = Vec::with_capacity(replication.collections.len());
        for collection in &replication.collections {
            let sampled = match self.sampled_documents(collection).await {
                Ok(sampled) => sampled,
                Err(error) => {
                    observed.push(json!({"collection":collection,"acknowledgement_unavailable":format!("{error:#}")}));
                    continue;
                }
            };
            observed.push(
                match admin
                    .replication_acknowledged(&replication.peer_id, collection, &sampled)
                    .await
                {
                    Ok(acknowledged) => json!({
                        "collection": collection,
                        "sampled_documents": sampled.len(),
                        "acknowledged_documents": acknowledged.iter().filter(|done| **done).count(),
                    }),
                    Err(error) => {
                        json!({"collection":collection,"acknowledgement_unavailable":error.to_string()})
                    }
                },
            );
        }
        observed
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
        let verb = Verb::named(&words);
        let standing = self.ensure_node_administrator(actor.as_ref()).await;
        let standing = match verb {
            Some(_) => standing,
            None => Ok(standing?),
        };
        let admin = EmbeddedRemoteP2pAdmin::new(self.node.clone());
        let options = &options;
        let allowed: &[&str] = match words.as_slice() {
            ["status"] | ["pairings", "list"] => &["details"],
            ["network", "list"] | ["enrollment", "pending" | "history"] => &[],
            ["enrollment", "offer"] => &["valid_for_secs"],
            ["pairings", "get"] => &["peer_id", "details"],
            ["network", "get"] => &["peer_id"],
            ["schema", "sync"] => &["version_ids"],
            ["collections", "add"] => &["peer_id", "collections", "filter"],
            ["collections", "remove"] => &["peer_id", "collections"],
            ["collections", "pull"] => &["collection"],
            ["collections", "list"] => &["peer_id"],
            ["enrollment", "approve"] => &["request_id", "level", "agents", "lease_seconds"],
            ["enrollment", "renewal-policy"] => &["auto_renew", "lease_seconds"],
            ["enrollment", "deny" | "revoke"] => &["request_id"],
            ["enrollment", "request"] => &["offer_token", "name"],
            _ => {
                let resource = words.first().copied().filter(|word| {
                    matches!(
                        *word,
                        "status" | "network" | "collections" | "schema" | "pairings" | "enrollment"
                    )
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
                let projection = self.enrollment(&actor).await?;
                let connected = admin.active_peers().await?;
                let own = own_peer_id(&admin).await?;
                let members = enrolled_members(&projection, own.as_deref(), chrono::Utc::now());
                let mut peers = network_peers(&members, &connected);
                let observed_count = peers.len();
                peers.truncate(50);
                Ok(reply(
                    json!({"peers":peers}),
                    None,
                    json!({"connected_peers":bounded_observation(connected),"conflict":projection.conflict,"observed_count":observed_count,"limit":50}),
                ))
            }
            ["network", "get"] => {
                let peer = text("peer_id")?;
                transport_peer(peer)?;
                let projection = self.enrollment(&actor).await?;
                let active = admin.active_peers().await?;
                let own = own_peer_id(&admin).await?;
                let members = enrolled_members(&projection, own.as_deref(), chrono::Utc::now());
                let enrolled = network_peers(&members, &active)
                    .into_iter()
                    .find(|entry| entry.peer_id == peer);
                let connected = active
                    .iter()
                    .any(|entry| transport_entry_names_peer(entry, peer));
                let next_call = enrolled
                    .is_none()
                    .then(|| json!({"argv":["p2p","network","list"]}));
                Ok(reply(
                    json!({"peer_id":peer,"enrolled_peer":enrolled,"connected":connected}),
                    next_call,
                    json!({"conflict":projection.conflict}),
                ))
            }
            ["pairings", "list" | "get"] => {
                let peer = (words[1] == "get").then(|| text("peer_id")).transpose()?;
                if let Some(peer) = peer {
                    transport_peer(peer)?;
                }
                let projection = self.enrollment(&actor).await?;
                let active = admin.active_peers().await?;
                let replications = peer_replications(&admin, peer).await?;
                let now = chrono::Utc::now();
                let own = own_peer_id(&admin).await?;
                let members = enrollment_members(&projection, own.as_deref(), now);
                let mut paired = pairings(&members, &active, &replications, now);
                paired.retain(|pairing| peer.is_none_or(|peer| pairing.peer_id == peer));
                let observed_count = paired.len();
                paired.truncate(50);
                let connected: Vec<_> = active
                    .into_iter()
                    .filter(|entry| peer.is_none_or(|peer| transport_entry_names_peer(entry, peer)))
                    .collect();
                let replicators: Vec<_> =
                    admin
                        .list_replicators()
                        .await?
                        .into_iter()
                        .filter(|entry| {
                            peer.is_none_or(|peer| {
                                entry.address.as_deref().is_some_and(|address| {
                                    transport_entry_names_peer(address, peer)
                                }) || entry
                                    .id
                                    .as_deref()
                                    .is_some_and(|id| transport_entry_names_peer(id, peer))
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
                    json!({"pairings":paired}),
                    None,
                    json!({"connected_peers":bounded_observation(connected),"replicators":replicators,"conflict":projection.conflict,"observed_count":observed_count,"limit":50,"details_call":details_call}),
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
            ["schema", "sync"] => {
                self.admit(Verb::SchemaSync, standing, None)?;
                let next = || json!({"argv":["help","schema"]});
                let version_ids: BTreeSet<String> = serde_json::from_value(
                    options
                        .get("version_ids")
                        .cloned()
                        .with_context(|| guided("version_ids is required", next()))?,
                )
                .with_context(|| {
                    guided(
                        "version_ids must be a list of collection version IDs",
                        next(),
                    )
                })?;
                ensure!(
                    !version_ids.is_empty()
                        && version_ids.len() <= MAX_VERSION_IDS
                        && version_ids.iter().all(|id| !id.trim().is_empty()),
                    guided(
                        format!("version_ids must hold 1 to {MAX_VERSION_IDS} nonempty collection version IDs"),
                        next()
                    )
                );
                let synced = admin
                    .sync_collection_versions(version_ids.into_iter().collect())
                    .await?;
                let next_call = if !synced.missing.is_empty() {
                    json!({"argv":["p2p","status"]})
                } else if let Some(first_inactive) = synced.inactive.first() {
                    json!({"argv":["schema","version","get",first_inactive]})
                } else {
                    json!({"argv":["schema","collection","list"]})
                };
                let mut obs = Map::new();
                if !synced.missing.is_empty() {
                    obs.insert(
                        "missing".into(),
                        json!("no connected peer served these versions, so this node does not hold them. Check that the peer holding them is connected (status) and that each ID is one its db schema lists, then run this call again"),
                    );
                }
                if !synced.inactive.is_empty() {
                    obs.insert(
                        "activation".into(),
                        json!("newly synced collection versions arrive inactive: inspect each with db [\"schema\",\"version\",\"get\",VERSION_ID], then preview with db [\"schema\",\"version\",\"preview\",\"activate\",VERSION_ID] and run its returned next_call.args (which carries options.digest) before querying or replicating"),
                    );
                }
                Ok(reply(
                    json!({"confirmed_version_ids":synced.confirmed,"inactive_version_ids":synced.inactive,"missing_version_ids":synced.missing}),
                    Some(next_call),
                    if obs.is_empty() {
                        Value::Null
                    } else {
                        Value::Object(obs)
                    },
                ))
            }
            ["collections", "add"] => {
                let peer = text("peer_id")?;
                transport_peer(peer)?;
                let held = admin.peer_replicators().hold(peer).await;
                let member = match &standing {
                    Ok(()) => self.enrolled_peer(&admin, &actor, peer).await?,
                    Err(_) => None,
                };
                self.admit(Verb::CollectionsAdd, standing, member.as_ref())?;
                let collections = Self::named_collections(options)?;
                let schema = self.admitted_collections(&collections).await?;
                let filters = Self::collection_filters(options, &collections)?;
                let address = member
                    .context("an admitted add has an enrolled peer")?
                    .candidate_ticket;
                let replication =
                    add_peer_collections(&admin, &held, &address, &collections, &filters).await?;
                drop(held);
                let governed: Vec<_> = schema
                    .iter()
                    .filter(|(_, identity)| identity.policy_resource.is_some())
                    .map(|(name, _)| name.clone())
                    .collect();
                Ok(reply(
                    json!({"peer_id":peer,"added":collections,"replication":replication,"direction":"this node to the peer"}),
                    Some(json!({"argv":["p2p","collections","list",peer]})),
                    json!({"local_schema":schema,"policy_collections":governed,"peer_schema_compatibility":"not_checked"}),
                ))
            }
            ["collections", "remove"] => {
                self.admit(Verb::CollectionsRemove, standing, None)?;
                let peer = text("peer_id")?;
                transport_peer(peer)?;
                let collections = Self::named_collections(options)?;
                if let Some(managed) = collections
                    .iter()
                    .find(|name| gents_protocol::peer_schema::is_managed_collection(name))
                {
                    bail!(guided(
                        format!("{managed} is a Gents-managed collection: it never replicates as application data, so there is nothing to remove. collections list shows the application collections that replicate"),
                        json!({"argv":["collections","list"]})
                    ));
                }
                let held = admin.peer_replicators().hold(peer).await;
                let replication = remove_peer_collections(&admin, &held, &collections).await?;
                drop(held);
                Ok(reply(
                    json!({"peer_id":peer,"removed":collections,"replication":replication}),
                    Some(json!({"argv":["p2p","collections","list",peer]})),
                    json!({"delivered_documents":"stay on the peer"}),
                ))
            }
            ["collections", "pull"] => {
                self.admit(Verb::CollectionsPull, standing, None)?;
                let collection = text("collection")?;
                validate_collection_identifier(collection)?;
                let named = BTreeSet::from([collection.to_owned()]);
                let schema = self.admitted_collections(&named).await?;
                ensure!(
                    schema.get(collection).is_some_and(|identity| identity.branchable),
                    guided(
                        format!("{collection} is not declared @branchable, so it has no collection-level history to pull; its documents arrive through the peer's replication toward this node"),
                        json!({"argv":["help","collections"]})
                    )
                );
                let collection_id = admin
                    .resolve_collection_id(collection)
                    .await?
                    .with_context(|| format!("collection {collection} has no collection ID"))?;
                admin.sync_branchable_collection(&collection_id).await?;
                Ok(reply(
                    json!({"pulled":collection,"collection_id":collection_id}),
                    None,
                    Value::Null,
                ))
            }
            ["collections", "list"] => {
                self.admit(Verb::CollectionsList, standing, None)?;
                let peer = options
                    .get("peer_id")
                    .map(|_| text("peer_id"))
                    .transpose()?;
                if let Some(peer) = peer {
                    transport_peer(peer)?;
                }
                let mut replications = peer_replications(&admin, peer).await?;
                let observed_count = replications.len();
                replications.truncate(50);
                let mut peers = Vec::with_capacity(replications.len());
                for replication in &replications {
                    let acknowledged = self.acknowledgements(&admin, replication).await;
                    peers.push(json!({"replication":replication,"acknowledged":acknowledged}));
                }
                Ok(reply(
                    json!({"peers":peers}),
                    None,
                    json!({"observed_count":observed_count,"limit":50,"acknowledgement_sample":ACKNOWLEDGEMENT_SAMPLE}),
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
                "Commands (prefix argv with \"p2p\"): [\"p2p\",\"status\"] (options: details?); [\"p2p\",\"network\",\"list\"]; [\"p2p\",\"network\",\"get\",PEER_ID]; [\"p2p\",\"collections\",\"list\"] (optional PEER_ID); [\"p2p\",\"collections\",\"add\",PEER_ID] (options: collections, filter?); [\"p2p\",\"collections\",\"remove\",PEER_ID] (options: collections); [\"p2p\",\"collections\",\"pull\",COLLECTION]; [\"p2p\",\"schema\",\"sync\"] (options: version_ids); [\"p2p\",\"pairings\",\"list\"] (options: details?); [\"p2p\",\"pairings\",\"get\",PEER_ID] (options: details?); [\"p2p\",\"enrollment\",\"offer\"] (options: valid_for_secs?); [\"p2p\",\"enrollment\",\"request\"] (options: offer_token, name?); [\"p2p\",\"enrollment\",\"pending\"]; [\"p2p\",\"enrollment\",\"approve\",REQUEST_ID] (options: level, agents?, lease_seconds?); [\"p2p\",\"enrollment\",\"deny\"|\"revoke\",REQUEST_ID]; [\"p2p\",\"enrollment\",\"renewal-policy\"] (options: auto_renew, lease_seconds?); [\"p2p\",\"enrollment\",\"history\"]. Call [\"help\",\"p2p\",TOPIC] for status, network, collections, schema, pairings, enrollment or scope. Identity comes from the running node and its agent. Mutation grants are explicit."
            } else {
                "Commands (prefix argv with \"p2p\"): [\"p2p\",\"status\"] (options: details?); [\"p2p\",\"network\",\"list\"]; [\"p2p\",\"network\",\"get\",PEER_ID]; [\"p2p\",\"collections\",\"list\"] (optional PEER_ID); [\"p2p\",\"pairings\",\"list\"] (options: details?); [\"p2p\",\"pairings\",\"get\",PEER_ID] (options: details?); [\"p2p\",\"enrollment\",\"pending\"]; [\"p2p\",\"enrollment\",\"history\"]. Call [\"help\",\"p2p\",TOPIC] for status, network, collections, schema, pairings, enrollment or scope. Identity comes from the running node and its agent. P2P mutations are not granted on this agent."
            }
        }
        Some("status" | "network") => "[\"p2p\",\"status\"] returns this node's node_did, native connected peer references (raw IDs or transport addresses) and native sync facts; pass options.details=true for native diagnostic counters. [\"p2p\",\"network\",\"list\"] lists up to 50 enrolled peers with exact DIDs and addresses; online means the transport holds a session with the peer now, admitted means this node has admitted and reached the peer for its current enrollment. [\"p2p\",\"network\",\"get\",PEER_ID] (or options.peer_id) validates the transport peer ID (hex) and returns enrolled_peer (null when that peer holds no current enrollment here) and connected, the observed transport session, which a peer can have without being enrolled. A node joins a network by enrolling (help topic enrollment).",
        Some("collections") => {
            if mutate {
                "Application collections replicate through the database's native replicators, one per peer, pushing from this node. Calls: {\"argv\":[\"p2p\",\"collections\",\"add\",PEER_ID],\"options\":{\"collections\":[\"Note\"]}} starts pushing every document of those collections, existing ones included, to an enrolled peer. {\"argv\":[\"p2p\",\"collections\",\"remove\",PEER_ID],\"options\":{\"collections\":[\"Note\"]}} stops it; documents already delivered stay on the peer. [\"p2p\",\"collections\",\"list\"] (optional PEER_ID) shows what replicates to each peer and, per collection, how many of up to 50 sampled documents the peer acknowledged. {\"argv\":[\"p2p\",\"collections\",\"pull\",COLLECTION]} catches a @branchable collection up from connected peers. Rules: 1-16 collections per call; each must exist on this node and be neither a view nor a Gents protocol, runtime or credential collection; add needs the peer enrolled and admitted here (admitted in pairings get); both nodes need the same collection definition (help topic schema). Filter: optional options.filter narrows an add per collection, e.g. {\"Note\":{\"status\":{\"_eq\":\"published\"}}}; every field it names must be declared @immutable and hold a scalar value. An add sets the collection's filter: adding a collection again without options.filter clears the filter it had. Direction: add is one-way, from this node to the peer. For changes to flow back, the peer also adds the collection toward this node, which needs this node enrolled in the peer's network. Access is separate from direction. A collection with @policy shares its policy across both nodes only when both nodes bind @policy on their collection definition (see help topic schema; p2p schema sync does not carry @policy), and its policy's read/update relations (e.g. reader and writer) decide both P2P merge visibility and actor access on either node: grant a read-granting relation to every receiving node's node DID (including this node's own node DID when peers will replicate updates back) so DefraDB can merge replicated updates, and grant the appropriate read or update relation to each actor DID that will read or edit the document, with config policy grant --subject DID --collection COLLECTION --doc DOC_ID --relation RELATION. In a collection without a policy every actor on the peer reads replicated documents, a matching document ID merges into the peer's own document, and its triggers fire. Revoking or losing the enrollment removes every replicator toward that peer; after it enrolls again, add the collections again. Confirm with collections list, then a read on the peer."
            } else {
                "Application collections replicate through the database's native replicators, one per peer, pushing from this node to an enrolled peer. Read-only command: [\"p2p\",\"collections\",\"list\"] (optional PEER_ID or options.peer_id) shows the application collections replicating to each peer and, per collection, how many of up to 50 sampled documents the peer acknowledged. Direction: replication is one-way, from this node to the peer; changes flow back only when the peer replicates toward this node too. Access is separate from direction: a collection with @policy shares its policy across both nodes only when both nodes bind @policy on their collection definition (p2p schema sync does not carry @policy; help topic schema), and its policy's read/update relations (e.g. reader and writer) decide both P2P merge visibility for receiving node DIDs and actor access on either node. This agent is read-only for P2P (mutations are disabled)."
            }
        }
        Some("schema") => {
            if mutate {
                "Both nodes need the same collection definition before documents replicate. Important for @policy collections: p2p schema sync does not transfer @policy — for an ungoverned @policy collection, activating a synced version serves the collection with no policy (while a @governed version carries a policy CID and refuses activation without the matching policy). To share a @policy collection so both nodes enforce it, define it locally on the receiving node instead: preview with db [\"schema\",\"collection\",\"preview\",\"create\"] and run its returned next_call.args using the same definition (type name, fields, @branchable) plus @policy(id: \"POLICY_ID\", resource: \"RESOURCE\") (on a shared Vera ledger the policy ID already exists; otherwise register the identical policy definition on the peer first with config policy create), which produces the matching collection ID while binding @policy locally. For collections without @policy, {\"argv\":[\"p2p\",\"schema\",\"sync\"],\"options\":{\"version_ids\":[\"VERSION_ID\"]}} fetches collection versions (1-64) from connected peers and answers with confirmed_version_ids (the versions this node now holds), inactive_version_ids (newly synced versions that arrived inactive), and missing_version_ids (the ones no connected peer served). Take VERSION_ID from the sending node: collections add reports each collection's version_id under observations.local_schema, and db schema lists them. Newly synced versions arrive inactive: inspect each with db [\"schema\",\"version\",\"get\",VERSION_ID], then preview with db [\"schema\",\"version\",\"preview\",\"activate\",VERSION_ID] and run its returned next_call.args (carrying options.digest) before querying or replicating into it."
            } else {
                "Both nodes need the same collection definition before documents replicate. Fetching collection versions from connected peers is a mutation, and this agent is read-only for P2P (mutations are disabled). Note that p2p schema sync does not transfer @policy: policy-protected collections must be defined locally with the matching definition (type name, fields, @branchable) plus @policy(id, resource). db schema lists the collection versions this node holds."
            }
        }
        Some("pairings") => "Read-only view of enrolled peers and what replicates to them. [\"p2p\",\"pairings\",\"list\"] (options: details?) and [\"p2p\",\"pairings\",\"get\",PEER_ID] (or options.peer_id; options: details?, boolean to add native replicator collections and filters) return pairings, one per approved enrollment that was not revoked: the peer's DID, its authorization_lease (state expired means it lapsed and the peer must enroll again; it is then neither admitted nor replicating), admitted (this node has admitted and reached the peer for that enrollment), connected (the transport holds a session now), collections (the application collections replicating to it) and replicating (admitted with at least one collection). An enrolled peer replicates nothing until collections add (help topic collections). Replicating is not proof of delivery: confirm with collections list, then a read on the peer.",
        Some("enrollment") => {
            if mutate {
                "Joining: the approving node runs {\"argv\":[\"p2p\",\"enrollment\",\"offer\"]} (optional options.valid_for_secs 1..=86400, default 3600) and hands offer_token to the joining node, which runs {\"argv\":[\"p2p\",\"enrollment\",\"request\"],\"options\":{\"offer_token\":\"...\"}} (optional options.name: the display name shown to the approver); the approver then finds it with {\"argv\":[\"p2p\",\"enrollment\",\"pending\"]} and approves it with {\"argv\":[\"p2p\",\"enrollment\",\"approve\",REQUEST_ID],\"options\":{\"level\":\"participant\"}} (or options.request_id; options.level is required and names what the member may do: \"peer\" admits the member to this node's network with no Agent and no access to this node (application data replication is separate: see collections); \"participant\" also lets it start sessions with this node's Agents and use those sessions; \"operator\" lets it administer this node. options.agents lists the Agents a participant may use, by DID or name; without it, every enabled Agent that neither administers this node nor reaches one that does. Choose peer for a node that only joins the network, participant for one whose User talks to this node's Agents, and operator only when asked for an administrator; a member is widened by approving a new request at the wider level and narrowed only after a revoke; optional options.lease_seconds 1..=7776000, default 30 days). Offers are single use: give each joining node its own offer, because requests from two nodes made with one offer are both refused. [\"p2p\",\"enrollment\",\"deny\",REQUEST_ID] signs a refusal of a pending request; [\"p2p\",\"enrollment\",\"revoke\",REQUEST_ID] ends an approved one. Approval first grants the requester that level under your own Agent identity; deny and revoke check the same Node administration standing under your own Agent identity; DefraDB refuses the decision unless you administer this Node, and then nothing changes. Approval enrolls the peer in this node's network, and this node then admits and dials it, so approve only a request you were asked to approve whose peer_did you checked. Enrollment is one-way: approval enrolls the requester in this node's network, not this node in the requester's. Enrollment in both directions needs each node enrolled in the other's network, through a second offer, request and approval the other way. Do not invent a DID or substitute an unsigned enrollment document. [\"p2p\",\"enrollment\",\"history\"] lists up to 50 current pending, approved, denied and revoked requests, newest first, with decision times and signers, and for an approved or revoked request this node granted, its level (and agents, a participant's Agent documents); requests that expired undecided or were superseded by the same peer's later request are omitted. Approved entries carry lease_state, lease_remaining_days and renewal_due, which turns true inside the last 7 days of the lease. Automatic renewal is off by default. {\"argv\":[\"p2p\",\"enrollment\",\"renewal-policy\"],\"options\":{\"auto_renew\":true,\"lease_seconds\"?:N}} sets auto_renew (bool) and an optional maximum lease_seconds (1..=7776000; omit to retain current) for this network; disabling it immediately stops automatic approvals. Renewal is re-enrollment before expiry: the same calls with a fresh offer, request and approval for the same peer; the approval takes the peer's next authorization sequence and supersedes the old generation in place, so what replicates to the peer keeps replicating. After expiry replication to the peer and its remote requests stop until it re-enrolls. An enrolled peer replicates nothing until collections add, a separate call (help topic collections). Revocation or expiry removes every replicator toward the peer, and re-enrolling restores none of them: run collections add again."
            } else {
                "Read-only enrollment commands: [\"p2p\",\"enrollment\",\"pending\"] lists pending requests awaiting a decision, and [\"p2p\",\"enrollment\",\"history\"] lists up to 50 current pending, approved, denied and revoked requests newest first with decision times, signers, granted level, lease_state, lease_remaining_days and renewal_due. This agent is read-only for P2P (mutations are disabled)."
            }
        }
        Some("scope") => "P2P carries signed enrollment records, plus the application collections a Node administrator replicates to an enrolled peer with the collections commands. Enrollment alone starts no application sync. Every p2p call needs Node administrator standing, changing anything needs the P2P mutation grant, and starting replication needs the peer's current enrollment; when that enrollment is revoked or expires, every replicator toward the peer is removed. Gents protocol, runtime and credential collections and views are never replicated as application data, whatever tool grants or document ACP say. A collection with a document policy replicates like any other; policy protection applies on a node only when that node's collection definition binds @policy (p2p schema sync does not carry it; help topic schema), and its policy's read/update relations (e.g. reader and writer) then decide access. Everything else stays on its home node; read it through db query. Enrollment is a separate signed authority.",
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
    fn replication_verbs_admit_as_the_lean_model() {
        use gents_lean_vocab::families::p2p_replication_verb_cases as family;

        family::replay::<Refusal, Verb>(|input| {
            replication::decide(
                input.verb,
                Facts {
                    mutate: input.facts.mutate,
                    administrator: input.facts.administrator,
                    enrolled: input.facts.enrolled,
                    route_applied: input.facts.route_applied,
                },
            )
        });
    }

    #[test]
    fn three_word_help_commands_keep_help_flag_instead_of_consuming_positional_id() {
        for (argv, topic) in [
            (vec!["collections", "add", "--help"], "collections"),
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
