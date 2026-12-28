use super::super::*;
use gents_store::identity::NodeIdentity;

pub(super) use crate::runtime::status::RuntimeStatusHandle;
pub(super) use crate::test_support::running_runtime::AgentRuntimeHome;
pub(super) use gents_documents::Tools;
pub(super) use gents_protocol::node_readiness::{
    AgentReadinessState, AgentReadinessUnavailableReason, NodeReadinessProcessState,
    NodeReadinessSnapshot,
};
pub(super) use gents_protocol::row::AgentRequest;
pub(super) use gents_store::graphql::escape_graphql_string;
pub(super) use gents_tools::surface::ToolCeiling;
pub(super) use serde_json::Value;

pub(super) async fn record_plugin_change(
    fixture: &AgentRuntimeHome,
    plugin_home: &std::path::Path,
    coordinate: &str,
    installed: Option<&gents_pack::pack::PackIdentity>,
) {
    let node_did = fixture.home.node_did();
    let observed = fixture
        .home
        .user_access
        .execute("{ Node { _docID node_did } }")
        .await
        .unwrap();
    let node_doc = observed["data"]["Node"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["node_did"] == node_did))
        .and_then(|row| row["_docID"].as_str())
        .expect("fixture Node")
        .to_owned();
    let node_binding = gents_documents::ConfigurationNodeBinding {
        node_did: identity::Did::new(node_did).unwrap(),
        doc_id: node_doc,
        enabled: true,
        default_agent_did: Some(fixture.binding.agent_did.clone()),
    };
    let access = fixture.agent_access();
    gents_pack::pack::record_plugin_store_change_as_with_node_binding(
        &access,
        node_did,
        access
            .actor_did()
            .map(identity::Did::new)
            .transpose()
            .unwrap(),
        gents_pack::pack::PluginStoreLocation {
            home: plugin_home,
            coordinate,
        },
        installed,
        Some(&node_binding),
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
}

/// Applies `fields` over the stored document named by `id`, through the
/// user's own signed desired-state transaction. Ordinary GraphQL mutations
/// are refused for a client-signed endpoint.
pub(super) async fn merge_fixture_document(
    access: &gents_store::config_client::ConfigAccess,
    operation: &'static str,
    collection: gents_store::collection::Collection,
    node_did: &str,
    id: &str,
    fields: Value,
) {
    let node_did = node_did.to_owned();
    let id = id.to_owned();
    access
        .transact_write(operation, |txn| {
            let node_did = node_did.clone();
            let id = id.clone();
            let fields = fields.clone();
            Box::pin(async move {
                let (_, mut document) = gents_documents::read_desired_state_record_in_txn(
                    txn, collection, &node_did, &id,
                )
                .await?
                .expect("fixture document must exist before its update");
                if let (Some(target), Some(source)) = (document.as_object_mut(), fields.as_object())
                {
                    for (key, value) in source {
                        target.insert(key.clone(), value.clone());
                    }
                }
                let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                    gents_documents::DesiredStateApplyDocument {
                        collection,
                        add: document.clone(),
                        update: document,
                    },
                ])?;
                gents_documents::apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

/// Creates an AgentSession through the requesting User's signed transaction.
/// `working_agent` receives the working relationship that lets that Agent read
/// the session under ACP.
pub(super) async fn create_user_agent_session(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    requester_did: Option<&str>,
    session_id: &str,
    agent_did: &str,
    working_agent: Option<&str>,
) {
    let node_did = node_did.to_owned();
    let requester_did = requester_did.map(str::to_owned);
    let session_id = session_id.to_owned();
    let agent_did = agent_did.to_owned();
    let working_agent = working_agent.map(str::to_owned);
    access
        .transact_write("test.runtime.agent_session", |txn| {
            let node_did = node_did.clone();
            let requester_did = requester_did.clone();
            let session_id = session_id.clone();
            let agent_did = agent_did.clone();
            let working_agent = working_agent.clone();
            Box::pin(async move {
                let response = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                        &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentSession", serde_json::json!({
                            "session_id": session_id,
                            "node_did": node_did,
                            "requester_did": requester_did,
                            "agent_did": agent_did,
                            "relationships_pending": false,
                            "created_at": "2026-11-04T00:00:00Z"
                        })).await}),
                        gents_protocol::schemas::AGENT_SESSION,
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&response, "AgentSession")?;
                if let Some(working_agent) = working_agent {
                    let working_agent = identity::Did::new(&working_agent)?;
                    txn.add_actor_relationship("AgentSession", &doc, "working_agent", &working_agent)
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

/// The Agent of `fixture` with read and update grants on the runtime's
/// configuration, as the Engineer's self-configuration grants them.
pub(super) async fn agent_config_access(
    fixture: &AgentRuntimeHome,
) -> gents_store::config_client::ConfigAccess {
    use gents_store::config_client::NodePermission;
    let runtime_did = fixture.home.node_identity.did();
    let admin = gents_store::config_client::ConfigAccess::local_as(
        fixture.home.node.clone(),
        runtime_did.parse().unwrap(),
    );
    let agent_did = identity::Did::new(fixture.agent.did()).unwrap();
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
    ] {
        admin
            .grant_node_permission(&agent_did, permission)
            .await
            .unwrap();
    }
    fixture
        .home
        .user_access
        .transact_write("test.runtime.agent_config", |txn| {
            let agent_did = &agent_did;
            Box::pin(async move {
                gents_documents::grant_selected_self_configuration(
                    txn,
                    runtime_did,
                    agent_did.as_str(),
                )
                .await
            })
        })
        .await
        .unwrap();
    gents_store::config_client::ConfigAccess::local_managed_agent(
        fixture.home.node.clone(),
        agent_did,
        fixture.agent.as_ref(),
    )
    .unwrap()
}

pub(super) async fn held_runtime_fixture(
    name: &str,
    backend_id: &str,
    endpoint: &str,
) -> AgentRuntimeHome {
    held_runtime_fixture_with_status(name, backend_id, endpoint, 1, "healthy").await
}

/// An [`AgentRuntimeHome`] whose Agent also holds node grants to read,
/// update and delete documents and change relationships.
pub(super) async fn held_runtime_fixture_with_status(
    name: &str,
    backend_id: &str,
    endpoint: &str,
    max_concurrent: i64,
    probe_status: &str,
) -> AgentRuntimeHome {
    let fixture = AgentRuntimeHome::start(
        name,
        Some(backend_id),
        endpoint,
        max_concurrent,
        probe_status,
    )
    .await;
    grant_held_agent_operations(
        &fixture.home.node,
        fixture.home.node_identity.as_ref(),
        fixture.agent.as_ref(),
    )
    .await;
    fixture
}

pub(super) async fn grant_held_agent_operations(
    node: &Arc<defra_node::Node>,
    runtime: &dyn NodeIdentity,
    agent: &dyn NodeIdentity,
) {
    use gents_store::config_client::NodePermission;
    let admin = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        runtime.did().parse().unwrap(),
    );
    let agent_did = identity::Did::new(agent.did()).unwrap();
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::DocumentDelete,
        NodePermission::DacRelationAdd,
        NodePermission::DacRelationDelete,
    ] {
        admin
            .grant_node_permission(&agent_did, permission)
            .await
            .unwrap();
    }
}

pub(super) async fn create_held_agent_request(
    node: &Arc<defra_node::Node>,
    node_did: &str,
    agent: &dyn NodeIdentity,
    request_id: &str,
    session_id: &str,
    content: &str,
) -> String {
    let did = agent.did();
    let mut create = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        request_id,
        gents_protocol::request_admission::RequestScope::new(node_did, did, did, session_id),
        content,
        "interactive",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(did),
    );
    gents_session::request::admission::sign_agent_request_create(agent, &mut create)
        .await
        .unwrap();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        did.parse().unwrap(),
        agent,
    )
    .unwrap();
    let response = access
        .write(
            "test.runtime.create_request",
            &gents_store::test_support::filed_rows_as(&access, &create.graphql_mutation().unwrap())
                .await,
        )
        .await
        .unwrap();
    gents_store::graphql::created_doc_id(&response, "AgentRequest").unwrap()
}

pub(super) async fn read_request_state_and_generation(
    access: &gents_store::config_client::ConfigAccess,
    request_id: &str,
) -> (Option<String>, Option<i64>) {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::new()
            .field(fields::LIFECYCLE_STATE)
            .field(fields::EXECUTED_RUNTIME_GENERATION),
    )
    .filter(Filter::eq(fields::REQUEST_ID, request_id))
    .limit(1)
    .render();
    let response = access.read(&query).await.unwrap();
    let row = &response["data"]["AgentRequest"][0];
    (
        row["lifecycle_state"].as_str().map(str::to_owned),
        row["executed_runtime_generation"].as_i64(),
    )
}

pub(super) fn request(agent_did: Option<&str>, session_id: &str) -> AgentRequest {
    AgentRequest {
        retry_parent_request_doc_id: None,
        purpose: gents_protocol::request_admission::RequestPurpose::Normal,
        doc_id: "doc-1".to_string(),
        request_id: "req-1".to_string(),
        node_did: "did:test:test".to_string(),
        requester_did: None,
        agent_did: agent_did.unwrap_or_default().to_owned(),
        session_id: session_id.to_string(),
        content: "hello".to_string(),
        max_total_tokens: None,
        max_turns: None,
        input: Default::default(),
        execution_origin: None,
        created_at: "2026-04-09T00:00:00Z".to_string(),
        deadline: None,
        execution_generation: None,
        execution_lease_expires_at: None,
        execution_lease_secs: None,
        executed_model_name: None,
        executed_reasoning_effort: None,
        executed_service_tier: None,
        executed_inference_profile_id: None,
        executed_runtime_generation: None,
        request_hop: 0,
        interrupt_generation: None,
        caused_by_parent_request_id: None,
        caused_by_parent_request_doc_id: None,
        caused_by_parent_tool_call_id: None,
        caused_by_parent_tool_call_doc_id: None,
        caused_by_trigger_id: None,
        caused_by_trigger_kind: None,
        caused_by_source_doc_id: None,
        caused_by_correlation: None,
        caused_by_trigger_context: None,
        workspace_id: None,
        workspace_owner_node_did: None,
        workspace_authority: None,
        workspace_seal_hash: None,
    }
}

#[derive(Debug)]
pub(super) struct RuntimeStatusRow {
    pub(super) process_state: String,
    pub(super) active_generation: i64,
    pub(super) reconcile_phase: String,
    pub(super) last_reconcile_result: String,
    pub(super) last_reconcile_error: String,
    pub(super) updated_at: String,
}

#[derive(serde::Deserialize)]
struct RuntimeDiagnosticRow {
    reconcile_phase: String,
    last_reconcile_result: String,
    last_reconcile_error: String,
    updated_at: String,
}

pub(super) async fn fetch_runtime_status(
    node: &defra_node::Node,
    node_did: &str,
) -> RuntimeStatusRow {
    fetch_runtime_status_if_present(node, node_did)
        .await
        .expect("NodeRuntime row")
}

async fn fetch_runtime_status_if_present(
    node: &defra_node::Node,
    node_did: &str,
) -> Option<RuntimeStatusRow> {
    let escaped_node_did = escape_graphql_string(node_did);
    let query = format!(
        r#"{{
            NodeRuntime(filter: {{ node_did: {{ _eq: "{escaped_node_did}" }} }}, limit: 1) {{
                reconcile_phase
                last_reconcile_result
                last_reconcile_error
                updated_at
            }}
        }}"#
    );
    let response = node.execute(&query).await;
    assert!(
        !response.has_errors(),
        "NodeRuntime query failed: {:?}",
        response.errors
    );
    let value = response
        .data
        .as_ref()
        .and_then(|data| data.get("NodeRuntime"))
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first())
        .cloned()?;
    let diagnostic: RuntimeDiagnosticRow =
        serde_json::from_value(value).expect("decode NodeRuntime row");
    let readiness = fetch_node_readiness(node, node_did).await;
    Some(RuntimeStatusRow {
        process_state: readiness.process_state.as_str().to_string(),
        active_generation: i64::try_from(readiness.active_generation).unwrap_or(i64::MAX),
        reconcile_phase: diagnostic.reconcile_phase,
        last_reconcile_result: diagnostic.last_reconcile_result,
        last_reconcile_error: diagnostic.last_reconcile_error,
        updated_at: diagnostic.updated_at,
    })
}

pub(super) async fn wait_for_runtime_reconcile_phase(
    node: &defra_node::Node,
    node_did: &str,
    expected_reconcile_phase: &str,
) -> RuntimeStatusRow {
    gents_store::test_support::read_when_changed(
        node,
        "NodeRuntime",
        &format!("NodeRuntime {node_did} reaching reconcile_phase={expected_reconcile_phase}"),
        async || match fetch_runtime_status_if_present(node, node_did).await {
            Some(row) if row.reconcile_phase == expected_reconcile_phase => Ok(row),
            last => Err(format!(
                "{:?}",
                last.map(|row| (row.reconcile_phase, row.last_reconcile_result))
            )),
        },
    )
    .await
}

pub(super) async fn fetch_node_readiness(
    node: &defra_node::Node,
    node_did: &str,
) -> NodeReadinessSnapshot {
    let escaped_node_did = escape_graphql_string(node_did);
    let query = format!(
        r#"{{
            NodeReadiness(
                filter: {{ node_did: {{ _eq: "{escaped_node_did}" }} }},
                limit: 1
            ) {{
                snapshot_json
            }}
        }}"#
    );
    let response = node.execute(&query).await;
    assert!(
        !response.has_errors(),
        "NodeReadiness query failed: {:?}",
        response.errors
    );
    let snapshot_json = response
        .data
        .as_ref()
        .and_then(|data| data.get("NodeReadiness"))
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("snapshot_json"))
        .and_then(Value::as_str)
        .expect("NodeReadiness row");
    serde_json::from_str(snapshot_json).expect("decode node readiness snapshot")
}

pub(super) async fn wait_for_runtime_process_state(
    node: &defra_node::Node,
    node_did: &str,
    expected_process_state: &str,
) {
    let escaped_node_did = escape_graphql_string(node_did);
    gents_store::test_support::read_when_changed(
        node,
        "NodeReadiness",
        &format!("NodeReadiness {node_did} reaching process_state={expected_process_state}"),
        async || {
            let query = format!(
                r#"{{
                NodeReadiness(filter: {{ node_did: {{ _eq: "{escaped_node_did}" }} }}, limit: 1) {{
                    snapshot_json
                }}
            }}"#
            );
            let response = node.execute(&query).await;
            assert!(
                !response.has_errors(),
                "NodeReadiness query failed: {:?}",
                response.errors
            );
            let process_state = response
                .data
                .as_ref()
                .and_then(|data| data.get("NodeReadiness"))
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("snapshot_json"))
                .and_then(Value::as_str)
                .and_then(|snapshot| serde_json::from_str::<NodeReadinessSnapshot>(snapshot).ok())
                .map(|snapshot| snapshot.process_state);
            if process_state.map(NodeReadinessProcessState::as_str) == Some(expected_process_state)
            {
                Ok(())
            } else {
                Err(format!("{process_state:?}"))
            }
        },
    )
    .await;
}

pub(super) async fn update_backend_probe_status(
    node: &Arc<defra_node::Node>,
    node_did: &str,
    backend_id: &str,
    probe_status: &str,
) {
    let access =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), node_did.parse().unwrap());
    gents_inference::backends::registry::set_backend_probe_status_as(
        &access,
        node_did,
        backend_id,
        probe_status,
    )
    .await
    .unwrap();
}
