use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;

use gents_store::graphql::escape_graphql_string;

use super::graphql_helpers::graphql_nullable_string_literal;
use super::intervals::P2pIntervals;
use super::templates::resolve_template;
use gents_store::graphql::graphql_string_list_literal;

pub const REGISTRY_STALE_AFTER: Duration = Duration::from_secs(90);

/// Resolve informational registry liveness without granting any pairing or
/// routing authority.
pub fn heartbeat_is_fresh(ts: DateTime<Utc>, now: DateTime<Utc>, stale_after: Duration) -> bool {
    match now.signed_duration_since(ts).to_std() {
        Ok(age) => age <= stale_after,
        Err(_) => ts
            .signed_duration_since(now)
            .to_std()
            .map(|ahead| ahead <= stale_after)
            .unwrap_or(false),
    }
}

pub const DEFAULT_NETWORK_ID: &str = "default";

pub const DEFAULT_OFFERED_TEMPLATES: &[&str] = &["machine", "client"];

pub fn validate_offered_templates<I, S>(offered: I) -> Result<Vec<String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let offered = offered.into_iter().collect::<Vec<_>>();
    let mut seen = std::collections::BTreeSet::new();
    let mut out: Vec<String> = Vec::new();
    for id in offered {
        let id = id.as_ref().trim();
        if id.is_empty() {
            anyhow::bail!("offered scope template must not be blank");
        }
        if resolve_template(id).is_none() {
            anyhow::bail!("unknown offered scope template {id:?}");
        }
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEntry {
    pub peer_id: String,
    pub node_did: String,
    pub addresses: Vec<String>,
    pub templates: Vec<String>,
    pub display_name: Option<String>,
    pub status: String,
    pub network_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertKind {
    Full,
    Heartbeat,
}

#[derive(Clone, Debug)]
struct PublishedRegistryEntry {
    entry: RegistryEntry,
    at: Instant,
}

pub fn registry_upsert_mutation(entry: &RegistryEntry, now: &str, kind: UpsertKind) -> String {
    registry_upsert_mutation_for_publisher(entry, now, kind, None)
}

pub(crate) fn registry_upsert_mutation_for_publisher(
    entry: &RegistryEntry,
    now: &str,
    kind: UpsertKind,
    publisher: Option<&str>,
) -> String {
    let publisher = super::publisher_field_for_id(publisher);
    let peer_id = escape_graphql_string(&entry.peer_id);
    let node_did = escape_graphql_string(&entry.node_did);
    let addresses = graphql_string_list_literal(entry.addresses.iter().map(String::as_str));
    let templates = graphql_string_list_literal(entry.templates.iter().map(String::as_str));
    let display_name = graphql_nullable_string_literal(entry.display_name.as_deref());
    let status = escape_graphql_string(&entry.status);
    let network_id = escape_graphql_string(&entry.network_id);
    let now = escape_graphql_string(now);

    let update_block = match kind {
        UpsertKind::Full => format!(
            r#"update: {{
                    addresses: {addresses},
                    templates: {templates},
                    display_name: {display_name},
                    status: "{status}",
                    network_id: "{network_id}",
                    updated_at: "{now}"
                }}"#
        ),
        UpsertKind::Heartbeat => format!(
            r#"update: {{
                    addresses: {addresses},
                    templates: {templates},
                    status: "{status}",
                    updated_at: "{now}"
                }}"#
        ),
    };

    format!(
        r#"mutation {{
            upsert_PeerRegistry(
                filter: {{ peer_id: {{ _eq: "{peer_id}" }}, node_did: {{ _eq: "{node_did}" }} }},
                add: {{
                    {publisher}
                    peer_id: "{peer_id}",
                    node_did: "{node_did}",
                    addresses: {addresses},
                    templates: {templates},
                    display_name: {display_name},
                    status: "{status}",
                    network_id: "{network_id}",
                    registered_at: "{now}",
                    updated_at: "{now}"
                }},
                {update_block}
            ) {{ _docID }}
        }}"#
    )
}

/// A signed endpoint can create the row first; initialize absent heartbeat
/// metadata in the same transaction without overwriting operator edits.
pub(super) async fn publish_registry_heartbeat(
    node: &Arc<EmbeddedNode>,
    entry: &RegistryEntry,
    now: &str,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::peer_registry as fields, Delete, Filter, Input, Update,
    };
    let mutation = registry_upsert_mutation_for_publisher(
        entry,
        now,
        UpsertKind::Heartbeat,
        gents_store::local::document_acp::transport_publisher_node(node)?.as_deref(),
    );
    let network = Update::matching(
        Filter::eq(fields::PEER_ID, &entry.peer_id)
            .and(Filter::eq(fields::NODE_DID, &entry.node_did))
            .and(Filter::is_null(fields::NETWORK_ID)),
        Input::new().set(fields::NETWORK_ID, &entry.network_id),
    )
    .render();
    let registered = Update::matching(
        Filter::eq(fields::PEER_ID, &entry.peer_id)
            .and(Filter::eq(fields::NODE_DID, &entry.node_did))
            .and(Filter::is_null(fields::REGISTERED_AT)),
        Input::new().set(fields::REGISTERED_AT, now),
    )
    .render();
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        None,
        "p2p.upsert_registry_heartbeat",
        |txn| {
            let mutation = &mutation;
            let network = &network;
            let registered = &registered;
            Box::pin(async move {
                txn.execute(mutation).await?;
                txn.run(network).await?;
                txn.run(registered).await?;
                Ok::<(), anyhow::Error>(())
            })
        },
    )
    .await?;
    let retire_stale_peers = Delete::matching(
        Filter::eq(fields::NODE_DID, &entry.node_did)
            .and(Filter::ne(fields::PEER_ID, &entry.peer_id)),
    )
    .render();
    if let Err(error) = gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        None,
        "p2p.retire_stale_peer_registry",
        |txn| {
            let retire_stale_peers = &retire_stale_peers;
            Box::pin(async move {
                txn.run(retire_stale_peers).await?;
                Ok::<(), anyhow::Error>(())
            })
        },
    )
    .await
    {
        tracing::warn!(
            node_did = %entry.node_did,
            peer_id = %entry.peer_id,
            error = %error,
            "registry heartbeat: failed to retire stale PeerRegistry rows for rotated peer IDs"
        );
    }
    Ok(())
}

struct RegistryHeartbeatContext {
    node: Arc<EmbeddedNode>,
    p2p: Arc<dyn defra_p2p_adapter::P2POperations>,
    node_did: String,
    network_id: String,
    renewal_interval: Duration,
    published: Option<PublishedRegistryEntry>,
}

pub async fn run_registry_heartbeat(
    node: Arc<EmbeddedNode>,
    node_did: String,
    network_id: String,
    intervals: P2pIntervals,
    enrollment: Option<crate::p2p_reconcile::enrollment_reconcile::EnrollmentAuthorityHandle>,
    identity: Option<Arc<dyn gents_store::identity::NodeIdentity>>,
    cancel: CancellationToken,
) -> Result<()> {
    registry_heartbeat(
        node, node_did, network_id, intervals, enrollment, identity, cancel,
    )
    .await
}

async fn registry_heartbeat(
    node: Arc<EmbeddedNode>,
    node_did: String,
    network_id: String,
    intervals: P2pIntervals,
    enrollment: Option<crate::p2p_reconcile::enrollment_reconcile::EnrollmentAuthorityHandle>,
    identity: Option<Arc<dyn gents_store::identity::NodeIdentity>>,
    cancel: CancellationToken,
) -> Result<()> {
    if crate::peer_publication::idles(
        &node,
        gents_store::local::document_acp::Periodic::RegistryHeartbeat,
        &cancel,
    )
    .await
    {
        return Ok(());
    }
    let Some(p2p) = gents_store::node_access::operations(&node) else {
        crate::peer_publication::record_disabled(
            &node,
            gents_store::local::document_acp::Periodic::RegistryHeartbeat,
        );
        tracing::debug!("registry heartbeat idle because embedded node has no P2P transport");
        cancel.cancelled().await;
        return Ok(());
    };
    let mut gate = crate::peer_publication::PeerPublicationGate::new(
        node.clone(),
        gents_store::local::document_acp::Periodic::RegistryHeartbeat,
        enrollment,
        identity,
    );

    let mut interval = nuclei::time::interval(intervals.registry_heartbeat);
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let mut ctx = RegistryHeartbeatContext {
        node,
        p2p,
        node_did,
        network_id,
        renewal_interval: intervals.lease_renewal_interval(),
        published: None,
    };

    maybe_tick_registry(
        &mut gate,
        &mut ctx,
        &cancel,
        "registry heartbeat: initial self-registration failed; will retry",
    )
    .await;

    interval.tick().await;

    loop {
        nuclei::select! {
            _ = cancel.cancelled() => {
                let should_mark_offline = ctx.published.is_some()
                    || has_owned_online_registry_row(&ctx.node, &ctx.p2p, &ctx.node_did).await;
                if should_mark_offline {
                    if let Err(error) = tick_registry(
                        &ctx.node,
                        &ctx.p2p,
                        &ctx.node_did,
                        &ctx.network_id,
                        "offline",
                        &mut ctx.published,
                        ctx.renewal_interval,
                    )
                    .await
                    {
                        tracing::warn!(
                            node_did = %ctx.node_did,
                            error = %error,
                            "registry heartbeat: offline status write failed during shutdown"
                        );
                    }
                }
                return Ok(());
            }
            _ = interval.tick() => {
                maybe_tick_registry(
                    &mut gate,
                    &mut ctx,
                    &cancel,
                    "registry heartbeat: heartbeat tick failed; will retry next interval",
                )
                .await;
            }
            _ = gate.wait_for_wake() => {
                maybe_tick_registry(
                    &mut gate,
                    &mut ctx,
                    &cancel,
                    "registry heartbeat: audience-change tick failed; will retry next interval",
                )
                .await;
            }
        }
    }
}

async fn maybe_tick_registry(
    gate: &mut crate::peer_publication::PeerPublicationGate,
    ctx: &mut RegistryHeartbeatContext,
    cancel: &CancellationToken,
    failure_message: &'static str,
) {
    let Some(snapshot) = gate.evaluate(cancel).await else {
        return;
    };
    if !snapshot.activity.writes_peer_record() || cancel.is_cancelled() {
        return;
    }
    if let Err(error) = tick_registry(
        &ctx.node,
        &ctx.p2p,
        &ctx.node_did,
        &ctx.network_id,
        "online",
        &mut ctx.published,
        ctx.renewal_interval,
    )
    .await
    {
        tracing::warn!(
            node_did = %ctx.node_did,
            network_id = %ctx.network_id,
            error = %error,
            "{failure_message}"
        );
    }
}

async fn has_owned_online_registry_row(
    node: &Arc<EmbeddedNode>,
    p2p: &Arc<dyn defra_p2p_adapter::P2POperations>,
    node_did: &str,
) -> bool {
    use gents_protocol::document_query::{
        fields::peer_registry as fields, Filter, Query, Selection,
    };

    let peer_id = match p2p.local_peer_id().await {
        Ok(peer_id) => peer_id,
        Err(error) => {
            tracing::warn!(
                node_did = %node_did,
                error = %error,
                "registry heartbeat: failed to read local peer id while checking shutdown retraction"
            );
            return false;
        }
    };
    let query = Query::select(Selection::new().field(fields::STATUS))
        .filter(
            Filter::eq(fields::PEER_ID, &peer_id)
                .and(Filter::eq(fields::NODE_DID, node_did))
                .and(Filter::eq(fields::STATUS, "online")),
        )
        .limit(1)
        .render();
    let response =
        match gents_store::graphql::read_rendered(node, &query, "query owned online PeerRegistry")
            .await
        {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(
                    node_did = %node_did,
                    peer_id = %peer_id,
                    error = %error,
                    "registry heartbeat: failed to inspect owned PeerRegistry row during shutdown"
                );
                return false;
            }
        };
    match gents_store::graphql::rows::<serde_json::Value>(&response, "PeerRegistry") {
        Ok(rows) => !rows.is_empty(),
        Err(error) => {
            tracing::warn!(
                node_did = %node_did,
                peer_id = %peer_id,
                error = %error,
                "registry heartbeat: failed to decode PeerRegistry rows during shutdown"
            );
            false
        }
    }
}

async fn tick_registry(
    node: &std::sync::Arc<EmbeddedNode>,
    p2p: &Arc<dyn defra_p2p_adapter::P2POperations>,
    node_did: &str,
    network_id: &str,
    status: &str,
    published: &mut Option<PublishedRegistryEntry>,
    renewal_interval: Duration,
) -> Result<()> {
    gents_store::local::document_acp::ensure_node_publication(node).await?;
    let peer_id = p2p
        .local_peer_id()
        .await
        .map_err(|e| anyhow::anyhow!("local_peer_id: {e}"))?;

    let mut addresses = p2p
        .listen_addresses()
        .await
        .map_err(|e| anyhow::anyhow!("listen_addresses: {e}"))?;

    addresses.sort();
    addresses.dedup();
    anyhow::ensure!(
        !addresses.is_empty(),
        "P2P node has no listen address to publish in PeerRegistry"
    );

    let entry = RegistryEntry {
        peer_id: peer_id.clone(),
        node_did: node_did.to_string(),
        addresses,
        templates: validate_offered_templates(DEFAULT_OFFERED_TEMPLATES.iter().copied())
            .expect("built-in registry templates must resolve"),
        display_name: None,
        status: status.to_string(),
        network_id: network_id.to_string(),
    };
    let observed_at = Instant::now();
    let Some(publish_reason) =
        registry_publish_reason(published.as_ref(), &entry, observed_at, renewal_interval)
    else {
        tracing::trace!(
            peer_id = %entry.peer_id,
            node_did = %node_did,
            status = %status,
            "registry heartbeat: unchanged lease is not yet due for renewal"
        );
        return Ok(());
    };

    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    publish_registry_heartbeat(node, &entry, &now).await?;
    *published = Some(PublishedRegistryEntry {
        entry,
        at: Instant::now(),
    });

    tracing::debug!(
        peer_id = %peer_id,
        node_did = %node_did,
        status = %status,
        reason = publish_reason,
        "registry heartbeat: self-registration written"
    );

    Ok(())
}

fn registry_publish_reason(
    published: Option<&PublishedRegistryEntry>,
    entry: &RegistryEntry,
    now: Instant,
    renewal_interval: Duration,
) -> Option<&'static str> {
    let Some(published) = published else {
        return Some("initial");
    };
    if published.entry != *entry {
        Some("binding_changed")
    } else if now.duration_since(published.at) >= renewal_interval {
        Some("renewal")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heartbeat_upsert_update_block_omits_display_name_but_keeps_templates() {
        let entry = RegistryEntry {
            peer_id: "peer-hb".into(),
            node_did: "did:key:hb".into(),
            addresses: vec!["/ip4/1/tcp/9/p2p/peer-hb".into()],
            templates: vec!["conversation".into()],
            display_name: Some("should-not-appear-in-update".into()),
            status: "online".into(),
            network_id: "default".into(),
        };
        let m = registry_upsert_mutation(&entry, "2026-06-13T01:00:00Z", UpsertKind::Heartbeat);

        assert!(
            m.contains(r#"display_name: "should-not-appear-in-update""#),
            "add branch must still set display_name on first registration: {m}"
        );
        assert!(
            m.contains(r#"templates: ["conversation"]"#),
            "add branch must still set templates on first registration: {m}"
        );

        let update_portion = m
            .split_once("update: {")
            .expect("mutation must contain an update block")
            .1;
        assert!(
            !update_portion.contains("display_name"),
            "heartbeat update block must NOT contain display_name — it would clobber operator-set values: {update_portion}"
        );
        assert!(
            update_portion.contains("templates:"),
            "heartbeat update block must re-advertise templates: {update_portion}"
        );
    }

    #[test]
    fn operator_upsert_update_block_includes_display_name_and_templates() {
        let entry = RegistryEntry {
            peer_id: "peer-op".into(),
            node_did: "did:key:op".into(),
            addresses: vec!["/ip4/1/tcp/9/p2p/peer-op".into()],
            templates: vec!["conversation".into()],
            display_name: Some("my-node".into()),
            status: "online".into(),
            network_id: "default".into(),
        };
        let m = registry_upsert_mutation(&entry, "2026-06-13T01:00:00Z", UpsertKind::Full);

        let update_portion = m
            .split_once("update: {")
            .expect("mutation must contain an update block")
            .1;
        assert!(
            update_portion.contains(r#"display_name: "my-node""#),
            "operator update block must contain display_name: {update_portion}"
        );
        assert!(
            update_portion.contains("templates:"),
            "operator update block must contain templates: {update_portion}"
        );
    }

    #[test]
    fn validate_offered_templates_keeps_known_and_dedups() {
        let out = validate_offered_templates(["machine", "client", "machine"]).unwrap();
        assert_eq!(out, vec!["machine".to_string(), "client".to_string()]);
    }

    #[test]
    fn validate_offered_templates_preserves_an_empty_offer() {
        let out = validate_offered_templates(Vec::<String>::new()).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn validate_offered_templates_rejects_unknown_and_blank_values() {
        assert!(validate_offered_templates(["machine", "nope"]).is_err());
        assert!(validate_offered_templates(["machine", "  "]).is_err());
    }
}
