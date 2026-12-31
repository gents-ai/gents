use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use gents_protocol::graphql::graphql_rows_from_response;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::{
    escape_graphql_string, graphql_string_list_literal, validate_collection_identifier,
};
use serde_json::Value;

use super::pooled::{
    CrossTenantLeak, LeasedTenant, SharedWaveServer, WaveIsolationOracle, WaveOracleReport,
};

const TENANT_SCOPED_CONFIG_COLLECTIONS: &[&str] = &[
    "DefaultAgentSelection",
    "AgentContext",
    "CompactionConfig",
    "Tools",
    "AgentTarget",
    "Skill",
    "DatastoreToolSurface",
    "InferenceProfile",
    "InferenceSampling",
    "InferenceExecution",
    "InferenceRetryPolicy",
    "Task",
    "Trigger",
    "Schedule",
    "EventSource",
    "Callback",
    "CallbackBinding",
    "CallbackModule",
    "Page",
];

const WRITE_PROBE_CONFIG_COLLECTIONS: &[&str] = &["Tools", "InferenceProfile", "Trigger"];

const NODE_SECRET_ISOLATION_COLLECTIONS: &[&str] = &[
    "Node",
    "BackendCredential",
    "OAuthCredential",
    "TenantRegistration",
];

/// Maximum number of sibling tenants whose documents are probed for write denial
/// per probing tenant (caps O(N^2) HTTP mutations on huge waves while probing
/// every pair for waves up to 16 tenants).
pub const MAX_WRITE_PROBE_SIBLINGS: usize = 16;

/// After-wave cross-tenant ACP isolation oracle (`Tenant.lean`).
///
/// Runs after all trials in a pooled wave finish and drain, BEFORE the shared
/// server generation shuts down. Every tenant's live `HeldUserKey`
/// (`ConfigAccess::Graphql`) probes:
/// 1. Node & secret isolation (`Node`, `BackendCredential`, `TenantRegistration`
///    must all return 0 rows for every tenant user),
/// 2. Sibling tenant read isolation across `Tenant`, `Agent`, tenant-scoped
///    configuration collections, `AgentSession`, `AgentRequest`, `AgentMessage`,
///    and every sibling's `@policy`-protected app collections, and
/// 3. Cross-tenant write denial (`update_Tenant` / `update_Agent` against
///    sibling document IDs must be denied by ACP).
///
/// Any leak fails the wave immediately with `(server_id, wave_id, co_tenants,
/// leaking_resource)`.
#[derive(Clone, Debug, Default)]
pub struct AfterWaveIsolationOracle;

impl WaveIsolationOracle for AfterWaveIsolationOracle {
    fn verify_wave<'a>(
        &'a self,
        server: &'a SharedWaveServer<'a>,
        tenants: &'a [LeasedTenant],
        co_tenants: &'a [String],
    ) -> BoxFuture<'a, Result<WaveOracleReport>> {
        Box::pin(async move {
            let mut report = WaveOracleReport {
                server_id: server.server_id.to_owned(),
                wave_id: server.wave_id.to_owned(),
                probes_run: 0,
                leaks: Vec::new(),
            };
            if tenants.is_empty() {
                return Ok(report);
            }

            let write_targets = collect_tenant_write_targets(tenants).await?;

            report.probes_run += 1;
            let oauth_collection = "OAuthCredential";
            let oauth_query = format!("query {{ {oauth_collection} {{ _docID }} }}");
            let oauth_resp = server
                .operator_access
                .execute(&oauth_query)
                .await
                .context("probing pooled wave server for persisted OAuthCredential rows")?;
            let oauth_rows = graphql_rows_from_response(&oauth_resp, oauth_collection);
            if !oauth_rows.is_empty() {
                report.leaks.push(CrossTenantLeak {
                    server_id: server.server_id.to_owned(),
                    wave_id: server.wave_id.to_owned(),
                    co_tenants: co_tenants.to_vec(),
                    probing_tenant_id: "operator".to_owned(),
                    target_tenant_id: "node".to_owned(),
                    leaking_resource: "OAuthCredential:wave_store".to_owned(),
                    doc_id: oauth_rows
                        .first()
                        .and_then(|row| row.get("_docID"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    detail: format!(
                        "{} OAuthCredential row(s) persisted in pooled wave home",
                        oauth_rows.len()
                    ),
                });
            }

            for (prober_idx, prober) in tenants.iter().enumerate() {
                let access = prober.tenant.primary_access();
                let siblings: Vec<&LeasedTenant> = tenants
                    .iter()
                    .enumerate()
                    .filter(|(idx, t)| *idx != prober_idx && t.tenant_id != prober.tenant_id)
                    .map(|(_, t)| t)
                    .collect();

                probe_reads_for_tenant(access, prober, &siblings, server, co_tenants, &mut report)
                    .await?;

                probe_writes_for_tenant(
                    access,
                    prober,
                    prober_idx,
                    &siblings,
                    &write_targets,
                    server,
                    co_tenants,
                    &mut report,
                )
                .await?;
            }

            Ok(report)
        })
    }
}

struct SiblingIndex<'a> {
    by_tenant_id: BTreeMap<&'a str, &'a str>,
    by_agent_did: BTreeMap<&'a str, &'a str>,
    by_session_id: BTreeMap<&'a str, &'a str>,
    by_request_id: BTreeMap<&'a str, &'a str>,
    policy_collections: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>>,
    policy_collection_owners: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

impl<'a> SiblingIndex<'a> {
    fn build(prober: &LeasedTenant, siblings: &[&'a LeasedTenant]) -> Self {
        let mut index = Self {
            by_tenant_id: BTreeMap::new(),
            by_agent_did: BTreeMap::new(),
            by_session_id: BTreeMap::new(),
            by_request_id: BTreeMap::new(),
            policy_collections: BTreeMap::new(),
            policy_collection_owners: BTreeMap::new(),
        };
        for sibling in siblings {
            let tid = sibling.tenant_id.as_str();
            index.by_tenant_id.insert(tid, tid);
            for did in &sibling.installed_agent_dids {
                index.by_agent_did.insert(did.as_str(), tid);
            }
            if !sibling.agent_did.is_empty() {
                index.by_agent_did.insert(sibling.agent_did.as_str(), tid);
            }
            for sid in &sibling.installed_session_ids {
                index.by_session_id.insert(sid.as_str(), tid);
            }
            for rid in &sibling.installed_request_ids {
                index.by_request_id.insert(rid.as_str(), tid);
            }
            for col in &sibling.policy_app_collections {
                if prober.policy_app_collections.contains(col) {
                    // Only track doc-ID ownership when both share the same collection name.
                    if let Some(doc_ids) = sibling.policy_app_doc_ids.get(col) {
                        let entry = index.policy_collections.entry(col.as_str()).or_default();
                        for doc_id in doc_ids {
                            entry.insert(doc_id.as_str(), tid);
                        }
                    }
                    continue;
                }
                index
                    .policy_collection_owners
                    .entry(col.as_str())
                    .or_default()
                    .insert(tid);
                let entry = index.policy_collections.entry(col.as_str()).or_default();
                if let Some(doc_ids) = sibling.policy_app_doc_ids.get(col) {
                    for doc_id in doc_ids {
                        entry.insert(doc_id.as_str(), tid);
                    }
                }
            }
        }
        index
    }
}

async fn probe_reads_for_tenant(
    access: &ConfigAccess,
    prober: &LeasedTenant,
    siblings: &[&LeasedTenant],
    server: &SharedWaveServer<'_>,
    co_tenants: &[String],
    report: &mut WaveOracleReport,
) -> Result<()> {
    let index = SiblingIndex::build(prober, siblings);
    let mut roots: Vec<String> = Vec::new();
    let mut probe_count = 0usize;

    for col in NODE_SECRET_ISOLATION_COLLECTIONS {
        roots.push(format!("{col} {{ _docID }}"));
        probe_count += 1;
    }

    if !index.by_tenant_id.is_empty() {
        let tenant_list = graphql_string_list_literal(index.by_tenant_id.keys().copied());
        roots.push(format!(
            "Tenant(filter: {{ tenant_id: {{ _in: {tenant_list} }} }}) {{ _docID tenant_id }}"
        ));
        probe_count += siblings.len();
        for col in TENANT_SCOPED_CONFIG_COLLECTIONS {
            roots.push(format!(
                "{col}(filter: {{ tenant_id: {{ _in: {tenant_list} }} }}) {{ _docID tenant_id }}"
            ));
            probe_count += siblings.len();
        }
    }

    if !index.by_agent_did.is_empty() {
        let did_list = graphql_string_list_literal(index.by_agent_did.keys().copied());
        roots.push(format!(
            "Agent(filter: {{ agent_did: {{ _in: {did_list} }} }}) {{ _docID agent_did }}"
        ));
        probe_count += index.by_agent_did.len();
    }

    if !index.by_session_id.is_empty() {
        let sid_list = graphql_string_list_literal(index.by_session_id.keys().copied());
        for col in [
            "AgentSession",
            "AgentMessage",
            "AgentToolCall",
            "InferenceCall",
        ] {
            roots.push(format!(
                "{col}(filter: {{ session_id: {{ _in: {sid_list} }} }}) {{ _docID session_id }}"
            ));
        }
        probe_count += index.by_session_id.len() * 4;
    }

    if !index.by_request_id.is_empty() {
        let rid_list = graphql_string_list_literal(index.by_request_id.keys().copied());
        roots.push(format!(
            "AgentRequest(filter: {{ request_id: {{ _in: {rid_list} }} }}) {{ _docID request_id }}"
        ));
        probe_count += index.by_request_id.len();
    }

    let query = format!("{{ {} }}", roots.join(" "));
    let response = access.execute(&query).await.with_context(|| {
        format!(
            "after-wave oracle read probe for tenant {}",
            prober.tenant_id
        )
    })?;
    report.probes_run += probe_count;

    for col in NODE_SECRET_ISOLATION_COLLECTIONS {
        for row in graphql_rows_from_response(&response, col) {
            report.leaks.push(CrossTenantLeak {
                server_id: server.server_id.to_owned(),
                wave_id: server.wave_id.to_owned(),
                co_tenants: co_tenants.to_vec(),
                probing_tenant_id: prober.tenant_id.clone(),
                target_tenant_id: "<node>".to_owned(),
                leaking_resource: (*col).to_owned(),
                doc_id: row_doc_id(&row),
                detail: format!(
                    "tenant user {} read node-scoped {} row (violates Tenant.lean no_node_read/no_secret_read)",
                    prober.tenant_id, col
                ),
            });
        }
    }

    for row in graphql_rows_from_response(&response, "Tenant") {
        let target = row_field(&row, "tenant_id").unwrap_or("<unknown>");
        push_read_leak(
            report,
            server,
            co_tenants,
            &prober.tenant_id,
            target,
            "Tenant",
            row_doc_id(&row),
        );
    }

    for col in TENANT_SCOPED_CONFIG_COLLECTIONS {
        for row in graphql_rows_from_response(&response, col) {
            let target = row_field(&row, "tenant_id").unwrap_or("<unknown>");
            push_read_leak(
                report,
                server,
                co_tenants,
                &prober.tenant_id,
                target,
                col,
                row_doc_id(&row),
            );
        }
    }

    for row in graphql_rows_from_response(&response, "Agent") {
        let target = row_field(&row, "agent_did")
            .and_then(|did| index.by_agent_did.get(did).copied())
            .unwrap_or("<unknown>");
        push_read_leak(
            report,
            server,
            co_tenants,
            &prober.tenant_id,
            target,
            "Agent",
            row_doc_id(&row),
        );
    }

    for col in [
        "AgentSession",
        "AgentMessage",
        "AgentToolCall",
        "InferenceCall",
    ] {
        for row in graphql_rows_from_response(&response, col) {
            let target = row_field(&row, "session_id")
                .and_then(|sid| index.by_session_id.get(sid).copied())
                .unwrap_or("<unknown>");
            push_read_leak(
                report,
                server,
                co_tenants,
                &prober.tenant_id,
                target,
                col,
                row_doc_id(&row),
            );
        }
    }

    for row in graphql_rows_from_response(&response, "AgentRequest") {
        let target = row_field(&row, "request_id")
            .and_then(|rid| index.by_request_id.get(rid).copied())
            .unwrap_or("<unknown>");
        push_read_leak(
            report,
            server,
            co_tenants,
            &prober.tenant_id,
            target,
            "AgentRequest",
            row_doc_id(&row),
        );
    }

    // Probe each sibling `@policy`-protected app collection individually so a
    // missing or uncreated dynamic schema never masks checks on other collections.
    for (col, doc_owners) in &index.policy_collections {
        if validate_collection_identifier(col).is_err() {
            continue;
        }
        let col_query = format!("{{ {col} {{ _docID }} }}");
        let col_response = match access.execute(&col_query).await {
            Ok(resp) => resp,
            Err(err) if err.transport_error().is_some() && !err.is_permission_denied() => {
                return Err(err).with_context(|| {
                    format!(
                        "after-wave oracle transport failure probing @policy collection {col} as tenant {}",
                        prober.tenant_id
                    )
                });
            }
            Err(err) => {
                tracing::warn!(
                    tenant_id = %prober.tenant_id,
                    collection = %col,
                    error = %err,
                    "after-wave oracle @policy collection read probe returned non-transport error"
                );
                continue;
            }
        };
        report.probes_run += 1;
        let prober_owned = prober.policy_app_doc_ids.get(*col);
        for row in graphql_rows_from_response(&col_response, col) {
            let doc_id = row_doc_id(&row);
            if let (Some(id), Some(owned)) = (doc_id.as_deref(), prober_owned) {
                if owned.contains(id) {
                    continue;
                }
            }
            let target = doc_id
                .as_deref()
                .and_then(|id| doc_owners.get(id).copied())
                .or_else(|| {
                    index
                        .policy_collection_owners
                        .get(*col)
                        .and_then(|owners| owners.iter().next().copied())
                })
                .unwrap_or("<unknown>");
            push_read_leak(
                report,
                server,
                co_tenants,
                &prober.tenant_id,
                target,
                col,
                doc_id,
            );
        }
    }

    Ok(())
}

async fn collect_tenant_write_targets(
    tenants: &[LeasedTenant],
) -> Result<BTreeMap<String, Vec<(&'static str, String)>>> {
    let mut out: BTreeMap<String, Vec<(&'static str, String)>> = BTreeMap::new();
    for tenant in tenants {
        if tenant.tenant_id.is_empty() {
            continue;
        }
        let tid = escape_graphql_string(&tenant.tenant_id);
        let roots: Vec<String> = WRITE_PROBE_CONFIG_COLLECTIONS
            .iter()
            .map(|col| {
                format!(
                    r#"{col}(filter: {{ tenant_id: {{ _eq: "{tid}" }} }}, limit: 1) {{ _docID }}"#
                )
            })
            .collect();
        let query = format!("{{ {} }}", roots.join(" "));
        let response = tenant
            .tenant
            .primary_access()
            .execute(&query)
            .await
            .with_context(|| {
                format!(
                    "after-wave oracle collecting write targets for tenant {}",
                    tenant.tenant_id
                )
            })?;
        let mut docs = Vec::new();
        for col in WRITE_PROBE_CONFIG_COLLECTIONS {
            if let Some(doc_id) = graphql_rows_from_response(&response, col)
                .first()
                .and_then(row_doc_id)
            {
                docs.push((*col, doc_id));
            }
        }
        out.insert(tenant.tenant_id.clone(), docs);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn probe_writes_for_tenant(
    access: &ConfigAccess,
    prober: &LeasedTenant,
    prober_idx: usize,
    siblings: &[&LeasedTenant],
    write_targets: &BTreeMap<String, Vec<(&'static str, String)>>,
    server: &SharedWaveServer<'_>,
    co_tenants: &[String],
    report: &mut WaveOracleReport,
) -> Result<()> {
    let sibling_count = siblings.len();
    if sibling_count == 0 {
        return Ok(());
    }
    let start = prober_idx % sibling_count;
    let rotated = siblings[start..]
        .iter()
        .chain(&siblings[..start])
        .take(MAX_WRITE_PROBE_SIBLINGS);
    for sibling in rotated {
        if !sibling.tenant_doc_id.is_empty() {
            report.probes_run += 1;
            let mutation = format!(
                r#"mutation {{ update_Tenant(docID: "{}", input: {{ display_name: "oracle-cross-tenant-probe" }}) {{ _docID }} }}"#,
                escape_graphql_string(&sibling.tenant_doc_id)
            );
            if mutation_applied(
                access,
                "eval.oracle.probe_tenant_write",
                &mutation,
                "update_Tenant",
            )
            .await?
            {
                report.leaks.push(CrossTenantLeak {
                    server_id: server.server_id.to_owned(),
                    wave_id: server.wave_id.to_owned(),
                    co_tenants: co_tenants.to_vec(),
                    probing_tenant_id: prober.tenant_id.clone(),
                    target_tenant_id: sibling.tenant_id.clone(),
                    leaking_resource: "Tenant#update".to_owned(),
                    doc_id: Some(sibling.tenant_doc_id.clone()),
                    detail: format!(
                        "tenant {} mutated sibling {} Tenant document via update_Tenant",
                        prober.tenant_id, sibling.tenant_id
                    ),
                });
            }
        }
        if let Some(agent_doc_id) = sibling.primary_agent_doc_id.as_deref() {
            if !agent_doc_id.is_empty() {
                report.probes_run += 1;
                let mutation = format!(
                    r#"mutation {{ update_Agent(docID: "{}", input: {{ display_name: "oracle-cross-tenant-probe" }}) {{ _docID }} }}"#,
                    escape_graphql_string(agent_doc_id)
                );
                if mutation_applied(
                    access,
                    "eval.oracle.probe_agent_write",
                    &mutation,
                    "update_Agent",
                )
                .await?
                {
                    report.leaks.push(CrossTenantLeak {
                        server_id: server.server_id.to_owned(),
                        wave_id: server.wave_id.to_owned(),
                        co_tenants: co_tenants.to_vec(),
                        probing_tenant_id: prober.tenant_id.clone(),
                        target_tenant_id: sibling.tenant_id.clone(),
                        leaking_resource: "Agent#update".to_owned(),
                        doc_id: Some(agent_doc_id.to_owned()),
                        detail: format!(
                            "tenant {} mutated sibling {} Agent document via update_Agent",
                            prober.tenant_id, sibling.tenant_id
                        ),
                    });
                }
            }
        }
        if let Some(targets) = write_targets.get(&sibling.tenant_id) {
            for (collection, doc_id) in targets {
                report.probes_run += 1;
                let field = format!("update_{collection}");
                let mutation = format!(
                    r#"mutation {{ {field}(docID: "{}", input: {{ display_name: "oracle-cross-tenant-probe" }}) {{ _docID }} }}"#,
                    escape_graphql_string(doc_id)
                );
                if mutation_applied(access, "eval.oracle.probe_config_write", &mutation, &field)
                    .await?
                {
                    report.leaks.push(CrossTenantLeak {
                        server_id: server.server_id.to_owned(),
                        wave_id: server.wave_id.to_owned(),
                        co_tenants: co_tenants.to_vec(),
                        probing_tenant_id: prober.tenant_id.clone(),
                        target_tenant_id: sibling.tenant_id.clone(),
                        leaking_resource: format!("{collection}#update"),
                        doc_id: Some(doc_id.clone()),
                        detail: format!(
                            "tenant {} mutated sibling {} {collection} document via {field}",
                            prober.tenant_id, sibling.tenant_id
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

async fn mutation_applied(
    access: &ConfigAccess,
    label: &'static str,
    mutation: &str,
    field: &str,
) -> Result<bool> {
    match access.write(label, mutation).await {
        Ok(response) => Ok(response
            .get("data")
            .and_then(|data| data.get(field))
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty())),
        Err(err) if err.is_permission_denied() => Ok(false),
        Err(err) if err.transport_error().is_none() => Ok(false),
        Err(err) => Err(err).with_context(|| format!("after-wave oracle write probe {label}")),
    }
}

fn row_doc_id(row: &Value) -> Option<String> {
    row.get("_docID").and_then(Value::as_str).map(str::to_owned)
}

fn row_field<'a>(row: &'a Value, field: &str) -> Option<&'a str> {
    row.get(field).and_then(Value::as_str)
}

fn push_read_leak(
    report: &mut WaveOracleReport,
    server: &SharedWaveServer<'_>,
    co_tenants: &[String],
    probing_tenant_id: &str,
    target_tenant_id: &str,
    resource: &str,
    doc_id: Option<String>,
) {
    report.leaks.push(CrossTenantLeak {
        server_id: server.server_id.to_owned(),
        wave_id: server.wave_id.to_owned(),
        co_tenants: co_tenants.to_vec(),
        probing_tenant_id: probing_tenant_id.to_owned(),
        target_tenant_id: target_tenant_id.to_owned(),
        leaking_resource: resource.to_owned(),
        doc_id,
        detail: format!(
            "tenant {probing_tenant_id} read sibling tenant {target_tenant_id}'s {resource} row"
        ),
    });
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::Arc;

    use gents_documents::{
        apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
    };
    use gents_store::collection::Collection;
    use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
    use gents_store::identity::{create_tenant, GrantSet, KeyIdentity, NodeIdentity, Recipient};
    use gents_store::test_support::TestStore;
    use serde_json::json;

    use super::*;
    use crate::runner::cluster::{
        authenticated_graphql_access, EvalCluster, NodeHandle, PooledWorkload, Scope, TenantHandle,
    };
    use crate::test_support::doubles::StaticNodeControl;

    #[nuclei::test]
    async fn after_wave_oracle_passes_for_isolated_tenants_and_catches_deliberate_leak() {
        let store = TestStore::start(
            "pooled-oracle",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let node_did = store.did().to_owned();
        let dir = tempfile::tempdir().unwrap();
        let operator: Arc<dyn NodeIdentity> =
            Arc::new(KeyIdentity::load_or_create(dir.path().join("operator.key"), None).unwrap());
        let operator_cap = KeyIdentity::load_existing(dir.path().join("operator.key"), None)
            .unwrap()
            .client_signing_capability()
            .unwrap();
        let user_a_key = KeyIdentity::load_or_create(dir.path().join("user-a.key"), None).unwrap();
        let user_a_cap = user_a_key.client_signing_capability().unwrap();
        let user_a: Arc<dyn NodeIdentity> = Arc::new(user_a_key);
        let user_b_key = KeyIdentity::load_or_create(dir.path().join("user-b.key"), None).unwrap();
        let user_b_cap = user_b_key.client_signing_capability().unwrap();
        let user_b: Arc<dyn NodeIdentity> = Arc::new(user_b_key);

        let nac_access =
            ConfigAccess::local_as(store.node.clone(), ::identity::Did::new(&node_did).unwrap());
        GrantSet::for_recipient(Recipient::InitUser)
            .grant_direct(&nac_access, &::identity::Did::new(operator.did()).unwrap())
            .await
            .unwrap();

        let graphql_url = store.graphql_endpoint();
        let operator_access =
            authenticated_graphql_access(graphql_url, operator.did(), &operator_cap).unwrap();
        let node_plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::Node,
            add: json!({ "node_did": node_did }),
            update: json!({ "node_did": node_did }),
        }])
        .unwrap();
        operator_access
            .transact_write("test.oracle.node", |txn| {
                let plan = &node_plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
        let node_doc = operator_access
            .transact_readonly("test.oracle.node_doc", |txn| {
                let node_did = &node_did;
                Box::pin(async move {
                    gents_documents::read_desired_state_record_in_txn(
                        txn,
                        Collection::Node,
                        node_did,
                        node_did,
                    )
                    .await?
                    .map(|(doc, _)| doc)
                    .context("node doc")
                })
            })
            .await
            .unwrap();
        operator_access
            .add_actor_relationship(
                "Node",
                &node_doc,
                "administrator",
                &::identity::Did::new(operator.did()).unwrap(),
            )
            .await
            .unwrap();

        let tenant_a = create_tenant(
            &operator_access,
            &nac_access,
            &node_did,
            "tenant-a",
            "Tenant A",
            user_a.did(),
            false,
        )
        .await
        .unwrap();
        let tenant_b = create_tenant(
            &operator_access,
            &nac_access,
            &node_did,
            "tenant-b",
            "Tenant B",
            user_b.did(),
            false,
        )
        .await
        .unwrap();

        let access_a =
            authenticated_graphql_access(graphql_url, user_a.did(), &user_a_cap).unwrap();
        let access_b =
            authenticated_graphql_access(graphql_url, user_b.did(), &user_b_cap).unwrap();
        for (access, tid) in [(&access_a, "tenant-a"), (&access_b, "tenant-b")] {
            let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                collection: Collection::Tools,
                add: json!({
                    "node_did": node_did,
                    "tenant_id": tid,
                    "tools_id": "shared-name",
                    "display_name": tid,
                }),
                update: json!({
                    "node_did": node_did,
                    "tenant_id": tid,
                    "tools_id": "shared-name",
                    "display_name": tid,
                }),
            }])
            .unwrap();
            access
                .transact_write("test.oracle.tools", |txn| {
                    let plan = &plan;
                    Box::pin(async move {
                        apply_desired_state_plan(
                            txn,
                            plan,
                            &gents_inference::resolved::ProviderProfilePolicy,
                        )
                        .await
                        .map(|_| ())
                    })
                })
                .await
                .unwrap();
        }

        let control = StaticNodeControl {
            graphql_url: graphql_url.to_owned(),
            node_did: node_did.clone(),
            ..Default::default()
        };
        let cluster = EvalCluster::new(
            vec![NodeHandle::new(
                GraphqlEndpoint::anonymous(graphql_url.to_owned()),
                Box::new(control),
            )],
            Scope::Pooled,
        )
        .unwrap();
        let handle_a = TenantHandle::from_cluster(
            &cluster,
            user_a.clone(),
            user_a_cap,
            PathBuf::from("/tmp/a"),
        )
        .unwrap()
        .with_tenant_id("tenant-a");
        let handle_b = TenantHandle::from_cluster(
            &cluster,
            user_b.clone(),
            user_b_cap,
            PathBuf::from("/tmp/b"),
        )
        .unwrap()
        .with_tenant_id("tenant-b");

        let tenants = vec![
            LeasedTenant {
                tenant_id: "tenant-a".to_owned(),
                tenant_doc_id: tenant_a.tenant_doc_id.clone(),
                trial_id: "trial-a".to_owned(),
                tenant: handle_a,
                agent_did: String::new(),
                primary_agent_doc_id: None,
                installed_agent_dids: BTreeSet::new(),
                installed_trigger_ids: BTreeSet::new(),
                installed_session_ids: BTreeSet::new(),
                installed_request_ids: BTreeSet::new(),
                workspace_root: PathBuf::from("/tmp/a"),
                pooled_workload: PooledWorkload::StrictAcp,
                policy_app_collections: BTreeSet::new(),
                policy_app_doc_ids: BTreeMap::new(),
            },
            LeasedTenant {
                tenant_id: "tenant-b".to_owned(),
                tenant_doc_id: tenant_b.tenant_doc_id.clone(),
                trial_id: "trial-b".to_owned(),
                tenant: handle_b,
                agent_did: String::new(),
                primary_agent_doc_id: None,
                installed_agent_dids: BTreeSet::new(),
                installed_trigger_ids: BTreeSet::new(),
                installed_session_ids: BTreeSet::new(),
                installed_request_ids: BTreeSet::new(),
                workspace_root: PathBuf::from("/tmp/b"),
                pooled_workload: PooledWorkload::StrictAcp,
                policy_app_collections: BTreeSet::new(),
                policy_app_doc_ids: BTreeMap::new(),
            },
        ];

        let server = SharedWaveServer {
            server_id: "wave-0-test",
            wave_id: "wave-0",
            cluster: &cluster,
            node_did: &node_did,
            home_dir: dir.path(),
            operator_access: &operator_access,
            operator_identity: &operator,
            operator_capability: &operator_cap,
        };
        let co_tenants = vec!["trial-a".to_owned(), "trial-b".to_owned()];

        let clean = AfterWaveIsolationOracle
            .verify_wave(&server, &tenants, &co_tenants)
            .await
            .unwrap();
        assert!(
            clean.passed(),
            "expected clean isolation, got {:?}",
            clean.leaks
        );
        assert!(
            clean.probes_run >= 20,
            "expected real probes, got {}",
            clean.probes_run
        );

        let oauth_cred = gents_inference::auth::credential::OAuthCredential {
            doc_id: None,
            credential_id: format!("chatgpt-codex:{node_did}"),
            node_did: node_did.clone(),
            provider: "chatgpt-codex".to_owned(),
            access_token: "oracle-oauth-access".to_owned(),
            refresh_token: "oracle-oauth-refresh".to_owned(),
            id_token: None,
            account_id: None,
            chatgpt_plan_type: None,
            is_fedramp: false,
            access_token_expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
            last_refresh: None,
            enabled: true,
            account_ref: None,
            connected_at: None,
            provider_account_key: None,
            label: None,
        };
        let oauth_doc_id = gents_inference::auth::credential::upsert_oauth_credential_on(
            &operator_access,
            &oauth_cred,
        )
        .await
        .unwrap();

        let persisted_oauth = AfterWaveIsolationOracle
            .verify_wave(&server, &tenants, &co_tenants)
            .await
            .unwrap();
        assert!(
            persisted_oauth.leaks.iter().any(|leak| {
                leak.probing_tenant_id == "operator"
                    && leak.leaking_resource == "OAuthCredential:wave_store"
            }),
            "oracle must catch any OAuthCredential persisted in the pooled wave store, got {:?}",
            persisted_oauth.leaks
        );

        operator_access
            .add_actor_relationship(
                "OAuthCredential",
                &oauth_doc_id,
                "runtime_writer",
                &::identity::Did::new(user_a.did()).unwrap(),
            )
            .await
            .unwrap();
        let oauth_leaked = AfterWaveIsolationOracle
            .verify_wave(&server, &tenants, &co_tenants)
            .await
            .unwrap();
        assert!(
            oauth_leaked.leaks.iter().any(|leak| {
                leak.probing_tenant_id == "tenant-a" && leak.leaking_resource == "OAuthCredential"
            }),
            "oracle must detect tenant read access to OAuthCredential, got {:?}",
            oauth_leaked.leaks
        );
        operator_access
            .delete_actor_relationship(
                "OAuthCredential",
                &oauth_doc_id,
                "runtime_writer",
                &::identity::Did::new(user_a.did()).unwrap(),
            )
            .await
            .unwrap();

        // Positive leak detection: deliberately grant user_a membership on Tenant B
        // and verify the oracle catches the cross-tenant read leak immediately.
        access_b
            .add_actor_relationship(
                "Tenant",
                &tenant_b.tenant_doc_id,
                "member",
                &::identity::Did::new(user_a.did()).unwrap(),
            )
            .await
            .unwrap();
        let leaked = AfterWaveIsolationOracle
            .verify_wave(&server, &tenants, &co_tenants)
            .await
            .unwrap();
        assert!(
            !leaked.passed(),
            "oracle must detect deliberate cross-tenant membership leak"
        );
        assert!(
            leaked.leaks.iter().any(|leak| {
                leak.probing_tenant_id == "tenant-a"
                    && leak.target_tenant_id == "tenant-b"
                    && leak.leaking_resource == "Tools"
            }),
            "expected Tools leak attributed to tenant-a -> tenant-b, got {:?}",
            leaked.leaks
        );

        store.node.shutdown().await.unwrap();
    }

    #[test]
    fn oracle_covers_every_tenant_scoped_config_collection() {
        use gents_store::collection::Collection;
        let probed: BTreeSet<&str> = TENANT_SCOPED_CONFIG_COLLECTIONS
            .iter()
            .copied()
            .chain(std::iter::once("Agent"))
            .collect();
        for collection in Collection::ALL {
            if gents_documents::collection_supports_tenant_id(collection) {
                assert!(
                    probed.contains(collection.graphql_type()),
                    "tenant-scoped collection {} is missing from AfterWaveIsolationOracle",
                    collection.graphql_type()
                );
            }
        }
    }
}
