use rapidhash::{HashMapExt, RapidHashMap};
use std::sync::Arc;
use std::time::Duration;

use defra_node::Node as EmbeddedNode;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::permit::{dropped_terminal, recorded_failure, DroppedTerminal};
use super::{
    slot_accounting::{reconstructed_running_slot_count, slot_contribution, InferenceCallSlotRow},
    AdmissionRegistry, BackendAdmissionConfig,
};
use gents_loop::provider_call::admission::{
    set_terminal_failure_reason, terminal_failure_reason_observer, AdmissionCallContext, CallKind,
};
use gents_protocol::row::AgentRequest;
use gents_store::identity::NodeIdentity as _;
use gents_store::test_support::STALL_CEILING;

pub(super) async fn test_node() -> (
    gents_store::test_support::TestStore,
    gents_store::identity::ManagedAgentSigner,
) {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "inference-admission",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, _access) = signed_home.into_parts();
    let agent =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding).unwrap();
    let signer = agent.managed_agent_signer().unwrap();
    grant_test_agent(&db, &signer).await;
    (db, signer)
}

pub(crate) async fn grant_test_agent(
    db: &gents_store::test_support::TestStore,
    signer: &gents_store::identity::ManagedAgentSigner,
) {
    use gents_store::config_client::NodePermission;
    let admin = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(db.node_identity.did()).unwrap(),
    );
    let actor = identity::Did::new(signer.did()).unwrap();
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::DocumentDelete,
        NodePermission::DacRelationAdd,
        NodePermission::DacRelationDelete,
    ] {
        admin
            .grant_node_permission(&actor, permission)
            .await
            .unwrap();
    }
}

#[derive(Clone)]
struct TestRegistry {
    registry: AdmissionRegistry,
    node: Arc<EmbeddedNode>,
    agent_did: String,
    signer: gents_store::identity::ManagedAgentSigner,
}

impl TestRegistry {
    fn new(node: Arc<EmbeddedNode>, signer: gents_store::identity::ManagedAgentSigner) -> Self {
        Self {
            agent_did: signer.did().to_owned(),
            signer,
            registry: AdmissionRegistry::new(node.clone()),
            node,
        }
    }

    fn access(&self) -> gents_store::config_client::ConfigAccess {
        agent_access(&self.node, &self.signer)
    }

    fn reconcile_one(&self, generation: u64, cfg: BackendAdmissionConfig) {
        self.registry.reconcile(
            generation,
            &RapidHashMap::from_iter([(cfg.backend_id.clone(), cfg)]),
        );
    }

    async fn acquire_call_for_test(
        &self,
        context: &AdmissionCallContext,
    ) -> Result<super::permit::AdmissionPermit, super::AdmissionError> {
        self.registry
            .acquire_call_with_signer(
                Some(context),
                super::registry::TEST_SLOT_CONNECTION,
                None,
                None,
                gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
                Some(self.signer.clone()),
            )
            .await
    }
}

impl std::ops::Deref for TestRegistry {
    type Target = AdmissionRegistry;

    fn deref(&self) -> &Self::Target {
        &self.registry
    }
}

fn agent_access(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> gents_store::config_client::ConfigAccess {
    gents_store::config_client::ConfigAccess::local_with_agent_signer(
        node.clone(),
        identity::Did::new(signer.did()).unwrap(),
        signer.clone(),
    )
    .unwrap()
}

pub(crate) async fn seeded_request(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
    request_id: &str,
) -> AgentRequest {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    };

    let actor: identity::Did = signer.did().parse().unwrap();
    let access = agent_access(node, signer);
    let session_id = format!("session-{request_id}");
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(signer.node_did(), signer.did(), signer.did(), &session_id),
        "hello",
        "interactive",
        "2026-04-15T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(signer.did()),
    );
    create.admission.signature = signer.sign(&create.signing_payload()).await.unwrap();
    let mutation = create.graphql_mutation().unwrap();
    let doc_id = access.transact_write("test.inference.seed_request", |txn| {
        let mutation = &mutation;
        let session_id = &session_id;
        let actor = &actor;
        Box::pin(async move {
            let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                txn, gents_store::collection::Collection::Agent, signer.node_did(), signer.did(),
            ).await?.expect("selected Agent must be visible to its signer");
            let response = txn.execute_with_variables(
                "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                &serde_json::json!({"input": {"node_did": signer.node_did(), "agent_did": signer.did(),
                    "requester_did": signer.did(), "session_id": session_id, "created_at": "2026-04-15T00:00:00Z"}}),
            ).await?;
            let session_doc = gents_store::graphql::created_doc_id(&response, "AgentSession")?;
            txn.add_resource_relationship("AgentSession", &session_doc, "parent", "agents", &agent_doc).await?;
            txn.add_actor_relationship("AgentSession", &session_doc, "working_agent", actor).await?;
            let response = txn.execute(mutation).await?;
            let request_doc = gents_store::graphql::created_doc_id(&response, "AgentRequest")?;
            txn.add_resource_relationship("AgentRequest", &request_doc, "parent", "agents", &agent_doc).await?;
            txn.add_resource_relationship("AgentRequest", &request_doc, "session", "sessions", &session_doc).await?;
            txn.add_actor_relationship("AgentRequest", &request_doc, "working_agent", &identity::Did::new(signer.did())?).await?;
            Ok::<_, anyhow::Error>(request_doc)
        })
    }).await.expect("publish signed Agent session and request");
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 2) {{ {} }} }}"#,
        gents_store::graphql::escape_graphql_string(&doc_id),
        gents_protocol::row::AGENT_REQUEST_FIELDS,
    );
    let response = access.execute(&query).await.unwrap();
    let [row] = response["data"]["AgentRequest"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("selected Agent must see the seeded request");
    };
    let row: gents_protocol::row::AgentRequestRow = serde_json::from_value(row.clone()).unwrap();
    row.try_into().unwrap()
}

async fn test_context(
    registry: &TestRegistry,
    request_id: &str,
    backend_id: &str,
) -> AdmissionCallContext {
    let request = seeded_request(&registry.node, &registry.signer, request_id).await;
    AdmissionCallContext::for_request(&request, &registry.agent_did, backend_id)
}

fn config(
    backend_id: &str,
    max_concurrent: usize,
    max_queue_depth: usize,
) -> BackendAdmissionConfig {
    BackendAdmissionConfig {
        backend_id: backend_id.to_string(),
        max_concurrent,
        max_queue_depth,
        enabled: true,
        probe_status: "healthy".to_string(),
        measured_unhealthy: false,
        config_fingerprint: format!("{backend_id}:{max_concurrent}:{max_queue_depth}"),
    }
}

#[tokio::test]
async fn minted_calls_carry_identity_and_isolated_joins() {
    let context = AdmissionCallContext::for_request(
        &crate::test_support::agent_request("req-x"),
        "default",
        "backend-1",
    );
    assert!(context.current_join().is_none());
    let first = super::client::next_call(
        &context,
        "runtime-test",
        None,
        None,
        gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
        None,
    );
    assert_eq!(first.request_id, "req-x");
    assert_eq!(first.request_doc_id, "doc-req-x");
    assert_eq!(
        context.session_id(),
        "session-req-x",
        "the in-flight request's session id must be visible for x-session-id tagging"
    );
    let join = context.current_join().expect("join after mint");
    assert_eq!(
        (join.call_id.as_str(), join.call_seq),
        (first.call_id.as_str(), 1)
    );

    let second = super::client::next_call(
        &context,
        "runtime-test",
        None,
        None,
        gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
        None,
    );
    let join = context.current_join().expect("join after second mint");
    assert_eq!(
        (join.call_id.as_str(), join.call_seq),
        (second.call_id.as_str(), 2)
    );
    assert_ne!(first.call_id, second.call_id);

    let scoped = AdmissionCallContext::for_request(
        &crate::test_support::agent_request("req-scopes"),
        "default",
        "backend-1",
    );
    let compaction_context = scoped.for_call(CallKind::Compaction, 1);
    let title_context = scoped.for_call(CallKind::OneOff, 1);
    let (compaction_call, title_call) = tokio::join!(
        async {
            super::client::next_call(
                &compaction_context,
                "runtime-test",
                None,
                None,
                gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
                None,
            )
        },
        async {
            super::client::next_call(
                &title_context,
                "runtime-test",
                None,
                None,
                gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
                None,
            )
        }
    );
    let compaction_join = compaction_context.current_join().expect("compaction join");
    let title_join = title_context.current_join().expect("title join");
    assert_eq!(compaction_join.call_id, compaction_call.call_id);
    assert_eq!(compaction_join.call_kind, CallKind::Compaction);
    assert_eq!(title_join.call_id, title_call.call_id);
    assert_eq!(title_join.call_kind, CallKind::OneOff);
    assert_ne!(compaction_join.call_id, title_join.call_id);
}

const ADMISSION_TERMINAL_REASON_SOURCES: &[&str] = &[
    include_str!("controller.rs"),
    include_str!("permit.rs"),
    include_str!("registry.rs"),
];
const ADMISSION_CALL_STATE_SOURCES: &[&str] = &[
    include_str!("controller.rs"),
    include_str!("permit.rs"),
    include_str!("persistence.rs"),
    include_str!("registry.rs"),
];

fn string_literals_after(source: &'static str, needle: &str) -> Vec<&'static str> {
    let mut rest = source;
    let mut values = Vec::new();
    while let Some(start) = rest.find(needle) {
        let value_start = start + needle.len();
        let after_start = &rest[value_start..];
        let value_end = after_start.find('"').expect("string literal must close");
        values.push(&after_start[..value_end]);
        rest = &after_start[value_end + 1..];
    }
    values
}

fn rust_literal_terminal_reasons_from_admission_sources() -> Vec<&'static str> {
    let mut values = ADMISSION_TERMINAL_REASON_SOURCES
        .iter()
        .flat_map(|source| string_literals_after(source, "Some(\""))
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    values.sort_unstable();
    values.dedup();
    values
}

fn rust_literal_call_states_from_admission_sources() -> Vec<&'static str> {
    let patterns = [
        "call_state: \"",
        "add_call_mutation(call, \"",
        "persist_terminal_call(node, call, \"",
        "persist_existing_call_terminal(node, &call, \"",
    ];
    let mut values = ADMISSION_CALL_STATE_SOURCES
        .iter()
        .flat_map(|source| {
            patterns
                .iter()
                .flat_map(|pattern| string_literals_after(source, pattern))
        })
        .filter(|value| !value.contains('{'))
        .collect::<Vec<_>>();
    values.sort_unstable();
    values.dedup();
    values
}

fn assert_inference_call_rows_use_lean_vocabulary(rows: &[Value]) {
    let states = rust_literal_call_states_from_admission_sources();
    for row in rows {
        let request_doc_id = row
            .get("request_doc_id")
            .and_then(Value::as_str)
            .expect("InferenceCall row must include request_doc_id");
        assert!(
            !request_doc_id.is_empty(),
            "InferenceCall.request_doc_id must name the physical AgentRequest document"
        );
        let state = row
            .get("call_state")
            .and_then(Value::as_str)
            .expect("InferenceCall row must include call_state");
        assert!(
            states.contains(&state),
            "InferenceCall.call_state={state:?} is not in the admission InferenceCallState vocabulary"
        );
    }
}

async fn call_rows(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> Vec<Value> {
    let value = agent_access(node, signer)
        .execute(
            r#"{
                InferenceCall(order: { call_seq: ASC }) {
                    request_id
                    request_doc_id
                    node_did
                    call_seq
                    backend_id
                    agent_did
                    call_kind
                    call_state
                    failure_reason
                    queue_depth_at_enqueue
                }
            }"#,
        )
        .await
        .unwrap();
    let rows = value
        .get("data")
        .and_then(|data| data.get("InferenceCall"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_inference_call_rows_use_lean_vocabulary(&rows);
    rows
}

fn filter_backend_rows(rows: &[Value], backend_id: &str) -> Vec<Value> {
    rows.iter()
        .filter(|row| row.get("backend_id").and_then(Value::as_str) == Some(backend_id))
        .cloned()
        .collect()
}

async fn call_rows_for_backend(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
    backend_id: &str,
) -> Vec<Value> {
    filter_backend_rows(&call_rows(node, signer).await, backend_id)
}

fn running_slot_count_for_backend(rows: &[Value], backend_id: &str) -> usize {
    reconstructed_running_slot_count(rows.iter().map(slot_row_from_value), backend_id)
}

fn slot_row_from_value(row: &Value) -> InferenceCallSlotRow<'_> {
    InferenceCallSlotRow::new(
        row.get("backend_id")
            .and_then(Value::as_str)
            .expect("InferenceCall row must include backend_id"),
        row.get("call_state")
            .and_then(Value::as_str)
            .expect("InferenceCall row must include call_state"),
    )
}

fn state_count_for_backend(rows: &[Value], backend_id: &str, call_state: &str) -> usize {
    rows.iter()
        .filter(|row| {
            row.get("backend_id").and_then(Value::as_str) == Some(backend_id)
                && row.get("call_state").and_then(Value::as_str) == Some(call_state)
        })
        .count()
}

fn assert_reconstructed_slot_count(rows: &[Value], backend_id: &str, expected: usize) {
    assert_eq!(
        running_slot_count_for_backend(rows, backend_id),
        expected,
        "held backend slots are reconstructed from persisted InferenceCall rows with call_state=running"
    );
}

/// Reads the InferenceCall rows until `ready` holds, re-reading on every
/// change to the collection. A spawned call's row is no write of the reader's
/// own, so nothing it awaited makes the row durable; the change subscription is
/// armed before the first read so a write committed in between still wakes it
/// (`tla/DroppedPermitCleanup.tla`: `Changes` holds, `SleepQueued`,
/// `PollBudget` and `LateSubscribe` fail).
async fn await_call_rows(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
    awaited: &str,
    ready: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    gents_store::test_support::read_when_changed(node, "InferenceCall", awaited, async || {
        let rows = call_rows(node, signer).await;
        if ready(&rows) {
            return Ok(rows);
        }
        Err(Value::Array(rows))
    })
    .await
}

async fn backend_call_rows(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
    backend_id: &str,
    expected: usize,
) -> Vec<Value> {
    let rows = await_call_rows(
        node,
        signer,
        &format!("{expected} rows of {backend_id}"),
        |rows| filter_backend_rows(rows, backend_id).len() >= expected,
    )
    .await;
    filter_backend_rows(&rows, backend_id)
}

pub(crate) async fn wait_for_request_call_state(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
    request_id: &str,
    expected_state: &str,
) -> Value {
    let rows = await_call_rows(
        node,
        signer,
        &format!("request_id={request_id} state={expected_state}"),
        |rows| request_row_in_state(rows, request_id, expected_state).is_some(),
    )
    .await;
    request_row_in_state(&rows, request_id, expected_state)
        .cloned()
        .unwrap()
}

fn request_row_in_state<'a>(
    rows: &'a [Value],
    request_id: &str,
    expected_state: &str,
) -> Option<&'a Value> {
    rows.iter().find(|row| {
        row.get("request_id").and_then(Value::as_str) == Some(request_id)
            && row.get("call_state").and_then(Value::as_str) == Some(expected_state)
    })
}

fn row_text(row: &Value, field: &str) -> String {
    row[field]
        .as_str()
        .unwrap_or_else(|| panic!("InferenceCall row must include {field}: {row:?}"))
        .to_owned()
}

#[test]
fn rust_inference_call_state_vocabulary_matches_lean_model() {
    let owned: Vec<String> = rust_literal_call_states_from_admission_sources()
        .into_iter()
        .map(str::to_owned)
        .collect();
    gents_lean_vocab::families::inference_call_state_vocabulary::replay(&owned);
}

#[test]
fn persisted_call_start_source_follows_lean() {
    gents_lean_vocab::families::inference_call_persistence_may_start::replay::<String>(|input| {
        input.current == super::persistence::START_SOURCE
    });
}

#[test]
fn persisted_call_terminal_write_sources_follow_lean() {
    gents_lean_vocab::families::inference_call_persistence_may_install_terminal::replay::<String>(
        |input| {
            super::persistence::terminal_write_sources(&input.target)
                .is_some_and(|sources| sources.contains(&input.current.as_str()))
        },
    );
}

#[test]
fn rust_inference_call_terminal_reason_vocabulary_matches_lean_model() {
    let rust_reasons: Vec<String> = rust_literal_terminal_reasons_from_admission_sources()
        .into_iter()
        .map(str::to_owned)
        .collect();
    gents_lean_vocab::families::inference_call_terminal_reason_vocabulary::replay(&rust_reasons);
}

fn fleet_observation(
    rows: &[&Value],
    backend_id: &str,
    max_concurrent: u64,
) -> gents_lean_vocab::families::fleet_slot_accounting_contribution::SlotObservation {
    let reconstructed = reconstructed_running_slot_count(
        rows.iter().map(|row| slot_row_from_value(row)),
        backend_id,
    ) as u64;
    let contribution = match rows {
        [row] => slot_contribution(slot_row_from_value(row), backend_id) as u64,
        _ => reconstructed,
    };
    gents_lean_vocab::families::fleet_slot_accounting_contribution::SlotObservation {
        contribution,
        row_states: rows.iter().map(|row| row_text(row, "call_state")).collect(),
        row_backend_ids: rows.iter().map(|row| row_text(row, "backend_id")).collect(),
        reconstructed_running_count: reconstructed,
        slot_count: reconstructed,
        bounded_by_max_concurrent: reconstructed <= max_concurrent,
    }
}

#[tokio::test]
async fn generated_slot_accounting_fleet_cases_match_admission_runtime_boundary() {
    let contribution_cases =
        gents_lean_vocab::families::fleet_slot_accounting_contribution::cases::<String, String>();
    let bound_cases = gents_lean_vocab::families::fleet_slot_accounting_bound::cases();
    let backend_id = contribution_cases[0].input.backend_id.clone();
    for case in &contribution_cases {
        assert_eq!(case.input.backend_id, backend_id);
    }
    for case in &bound_cases {
        assert_eq!(case.input.backend_id, backend_id);
    }

    let (db, signer) = test_node().await;
    let node = db.node.clone();
    let registry = TestRegistry::new(node.clone(), signer.clone());
    registry.reconcile_one(1, config(&backend_id, 1, 1));

    let running_context = test_context(&registry, "req-fleet-running", &backend_id).await;
    let queued_context = test_context(&registry, "req-fleet-waiting", &backend_id).await;

    let mut running_permit = registry
        .acquire_call_for_test(&running_context)
        .await
        .unwrap();
    let running_row =
        wait_for_request_call_state(&node, &registry.signer, "req-fleet-running", "running").await;

    let queued_registry = registry.clone();
    let queued = tokio::spawn(async move {
        let mut queued_permit = queued_registry
            .acquire_call_for_test(&queued_context)
            .await
            .unwrap();
        queued_permit.finish_success(None).await.unwrap();
    });
    let queued_row =
        wait_for_request_call_state(&node, &registry.signer, "req-fleet-waiting", "queued").await;

    running_permit.finish_success(None).await.unwrap();
    drop(running_permit);
    queued.await.unwrap();

    let completed_row =
        wait_for_request_call_state(&node, &registry.signer, "req-fleet-running", "completed")
            .await;

    for case in contribution_cases {
        let row = match case.input.admission_state.as_str() {
            "acquired" | "executing" => &running_row,
            "waiting" => &queued_row,
            "released" => &completed_row,
            other => panic!("the admission scenario has no {other} checkpoint"),
        };
        let observation = fleet_observation(&[row], &backend_id, case.input.max_concurrent);
        case.check(observation);
    }

    for (index, case) in bound_cases.into_iter().enumerate() {
        let bounded_registry = TestRegistry::new(node.clone(), signer.clone());
        bounded_registry.reconcile_one(
            1,
            config(&backend_id, case.input.max_concurrent as usize, 1),
        );

        let completed_id = format!("req-fleet-bound-{index}-completed");
        let running_1_id = format!("req-fleet-bound-{index}-running-1");
        let running_2_id = format!("req-fleet-bound-{index}-running-2");
        let queued_id = format!("req-fleet-bound-{index}-queued");

        let completed_context = test_context(&bounded_registry, &completed_id, &backend_id).await;
        let mut permit = bounded_registry
            .acquire_call_for_test(&completed_context)
            .await
            .unwrap();
        permit.finish_success(None).await.unwrap();
        drop(permit);

        let first_context = test_context(&bounded_registry, &running_1_id, &backend_id).await;
        let second_context = test_context(&bounded_registry, &running_2_id, &backend_id).await;
        let queued_context = test_context(&bounded_registry, &queued_id, &backend_id).await;

        let mut first = bounded_registry
            .acquire_call_for_test(&first_context)
            .await
            .unwrap();
        let mut second = bounded_registry
            .acquire_call_for_test(&second_context)
            .await
            .unwrap();
        let queued_registry = bounded_registry.clone();
        let queued = tokio::spawn(async move {
            let mut permit = queued_registry
                .acquire_call_for_test(&queued_context)
                .await
                .unwrap();
            permit.finish_success(None).await.unwrap();
        });

        wait_for_request_call_state(&node, &signer, &queued_id, "queued").await;
        let prefix = format!("req-fleet-bound-{index}-");
        let rows = await_call_rows(
            &node,
            &signer,
            &format!("bound case {index} rows"),
            |rows| {
                rows.iter()
                    .filter(|row| {
                        row.get("request_id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| id.starts_with(&prefix))
                    })
                    .count()
                    >= case.input.active_count as usize
            },
        )
        .await;
        let scoped: Vec<Value> = rows
            .into_iter()
            .filter(|row| {
                row.get("request_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with(&prefix))
            })
            .collect();
        let ordered = [&running_1_id, &running_2_id, &queued_id, &completed_id].map(|request_id| {
            scoped
                .iter()
                .find(|row| row.get("request_id").and_then(Value::as_str) == Some(request_id))
                .unwrap_or_else(|| panic!("no InferenceCall row for {request_id}: {scoped:?}"))
        });
        assert_eq!(scoped.len(), ordered.len(), "{scoped:?}");
        let observation = fleet_observation(&ordered, &backend_id, case.input.max_concurrent);
        case.check(gents_lean_vocab::family::recode(&observation));

        first.finish_success(None).await.unwrap();
        drop(first);
        queued.await.unwrap();
        second.finish_success(None).await.unwrap();
        drop(second);
    }
}

#[tokio::test]
async fn call_kinds_share_backend_capacity_and_persist_their_kind() {
    let (db, signer) = test_node().await;
    let node = db.node.clone();
    for (index, case) in
        gents_lean_vocab::families::inference_dropped_permit_kinds_calls::cases::<String>()
            .into_iter()
            .enumerate()
    {
        let backend_id = format!("backend-kinds-{index}");
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(
            1,
            config(
                &backend_id,
                usize::try_from(case.input.capacity).unwrap(),
                usize::try_from(case.input.queue_depth).unwrap(),
            ),
        );
        let context = test_context(&registry, &format!("req-kinds-{index}"), &backend_id).await;
        let mut releases = Vec::new();
        let mut calls = Vec::new();
        for (position, kind) in case.input.kinds.iter().enumerate() {
            let kind = match kind.as_str() {
                "inference" => CallKind::Inference,
                "compaction" => CallKind::Compaction,
                "scheduled" => CallKind::Scheduled,
                "one_off" => CallKind::OneOff,
                other => panic!("unmodelled call kind {other}"),
            };
            let (release, finish) = tokio::sync::oneshot::channel::<()>();
            releases.push(release);
            let call_registry = registry.clone();
            let call_context = context.for_call(kind, 1);
            calls.push(tokio::spawn(async move {
                let mut permit = call_registry
                    .acquire_call_for_test(&call_context)
                    .await
                    .unwrap();
                finish.await.unwrap();
                permit.finish_success(None).await.unwrap();
            }));
            backend_call_rows(&node, &registry.signer, &backend_id, position + 1).await;
        }
        let held =
            backend_call_rows(&node, &registry.signer, &backend_id, case.input.kinds.len()).await;
        for release in releases {
            release.send(()).unwrap();
        }
        for call in calls {
            call.await.unwrap();
        }
        registry.drop_cleanup_idle().await;
        let finished =
            backend_call_rows(&node, &registry.signer, &backend_id, case.input.kinds.len()).await;
        case.check(
            gents_lean_vocab::families::inference_dropped_permit_kinds_calls::CallsOutput {
                held: held
                    .iter()
                    .map(|row| gents_lean_vocab::families::inference_dropped_permit_kinds_calls::HeldRow {
                        kind: row_text(row, "call_kind"),
                        call_state: row_text(row, "call_state"),
                    })
                    .collect(),
                slots_while_held: u64::try_from(running_slot_count_for_backend(&held, &backend_id))
                    .unwrap(),
                finished: finished
                    .iter()
                    .map(|row| gents_lean_vocab::families::inference_dropped_permit_kinds_calls::FinishedRow {
                        kind: row_text(row, "call_kind"),
                        call_state: row_text(row, "call_state"),
                        queue_depth_at_enqueue: row["queue_depth_at_enqueue"]
                            .as_u64()
                            .expect("queue_depth_at_enqueue"),
                    })
                    .collect(),
                slots_after_finish: u64::try_from(running_slot_count_for_backend(
                    &finished,
                    &backend_id,
                ))
                .unwrap(),
            },
        );
    }
}

#[tokio::test]
async fn dropped_permit_outcomes_match_lean_model() {
    let (db, signer) = test_node().await;
    let node = db.node.clone();
    for (index, case) in
        gents_lean_vocab::families::inference_dropped_permit_outcomes::cases::<String, String>()
            .into_iter()
            .enumerate()
    {
        let backend_id = format!("backend-dropped-{index}");
        let request_id = format!("req-dropped-permit-{index}");
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(1, config(&backend_id, 1, 1));
        let context = test_context(&registry, &request_id, &backend_id).await;
        let token = CancellationToken::new();
        if case.input.cancelled {
            token.cancel();
        }
        let observer = terminal_failure_reason_observer();
        let observer_for_drop = observer.clone();
        let call_context = context
            .for_call(CallKind::Inference, 1)
            .with_cancellation(token, observer);
        let permit = registry.acquire_call_for_test(&call_context).await.unwrap();
        let slots_while_held = running_slot_count_for_backend(
            &call_rows_for_backend(&node, &registry.signer, &backend_id).await,
            &backend_id,
        );
        if let Some(reason) = &case.input.observed {
            set_terminal_failure_reason(&observer_for_drop, reason.clone());
        }
        drop(permit);
        registry.drop_cleanup_idle().await;
        let rows = call_rows_for_backend(&node, &registry.signer, &backend_id).await;
        assert_eq!(rows.len(), 1);
        if let Some(observed) = &case.input.observed {
            assert_eq!(
                &recorded_failure(
                    observed,
                    chrono::Utc::now(),
                    gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
                )
                .0,
                observed,
                "the failure-text owner records a short plain reason unchanged"
            );
        }
        let persisted_reason = rows[0]["failure_reason"].as_str().unwrap();
        let recorded_reason = if persisted_reason == "Cancelled" {
            "cancelled"
        } else if persisted_reason == "StreamDroppedBeforeTerminalResponse" {
            "stream_dropped"
        } else if case
            .input
            .observed
            .as_deref()
            .map(|observed| {
                recorded_failure(
                    observed,
                    chrono::Utc::now(),
                    gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
                )
                .0
            })
            .as_deref()
            == Some(persisted_reason)
        {
            "observed_reason"
        } else {
            persisted_reason
        };
        let outcome = match dropped_terminal(case.input.cancelled, case.input.observed.clone()) {
            DroppedTerminal::Cancelled => "cancelled",
            DroppedTerminal::Observed(_) => "observed",
            DroppedTerminal::StreamDropped => "stream_dropped",
        };
        case.check(
            gents_lean_vocab::families::inference_dropped_permit_outcomes::DropOutput {
                outcome: outcome.to_string(),
                call_state: rows[0]["call_state"].as_str().unwrap().to_owned(),
                failure_reason: recorded_reason.to_owned(),
                slots_while_held: u64::try_from(slots_while_held).unwrap(),
                slots_after_drop: u64::try_from(running_slot_count_for_backend(&rows, &backend_id))
                    .unwrap(),
            },
        );
    }
}

#[tokio::test]
async fn invalid_provider_usage_still_publishes_the_modeled_terminal_observation() {
    use gents_lean_vocab::families::provider_usage_invalid_storage as wire;

    let (db, signer) = test_node().await;
    let node = db.node.clone();
    let registry = TestRegistry::new(node.clone(), signer);
    registry.reconcile_one(1, config("usage-backend", 1, 1));
    let access = registry.access();
    for (index, case) in gents_lean_vocab::families::provider_usage_invalid_storage::cases::<
        gents_protocol::usage::UsageCompleteness,
    >()
    .into_iter()
    .enumerate()
    {
        let request_id = format!("invalid-usage-{index}");
        let context = test_context(&registry, &request_id, "usage-backend").await;
        let usage: gents_protocol::usage::TokenUsage =
            gents_lean_vocab::family::recode(&case.input.observation);
        let mut permit = registry.acquire_call_for_test(&context).await.unwrap();
        permit
            .finish_success(Some(super::ProviderCallUsage(usage)))
            .await
            .unwrap();
        let response = access.execute(&format!(
            r#"{{ InferenceCall(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ call_state ended_at prompt_tokens completion_tokens cached_input_tokens cache_creation_input_tokens reasoning_output_tokens provider_total_tokens usage_completeness }} }}"#,
            gents_store::graphql::escape_graphql_string(&request_id)
        )).await.unwrap();
        let rows = response["data"]["InferenceCall"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{request_id}");
        let stored = &rows[0];
        assert_eq!(stored["call_state"], "completed", "{request_id}");
        assert!(stored["ended_at"].is_string(), "{request_id}");
        let columns: gents_protocol::usage::TokenUsageColumns =
            serde_json::from_value(stored.clone()).unwrap();
        let decoded = columns.observation().unwrap();
        let stored_completeness: gents_protocol::usage::UsageCompleteness =
            serde_json::from_value(stored["usage_completeness"].clone()).unwrap();
        let decoded_value = serde_json::to_value(decoded).unwrap();
        for (column, observation) in [
            ("prompt_tokens", "input_tokens"),
            ("completion_tokens", "output_tokens"),
            ("cached_input_tokens", "cached_input_tokens"),
            ("cache_creation_input_tokens", "cache_creation_input_tokens"),
            ("reasoning_output_tokens", "reasoning_output_tokens"),
            ("provider_total_tokens", "provider_total_tokens"),
        ] {
            assert_eq!(
                stored[column], decoded_value[observation],
                "{request_id} {column}"
            );
        }
        let summary = gents_protocol::usage::TokenUsageSummary::from_observations([decoded]).ok();
        case.check(wire::StoredOutput {
            for_storage: gents_lean_vocab::family::recode(&decoded),
            storage_completeness: stored_completeness,
            incomplete_calls: summary.map(|summary| summary.incomplete_calls),
            charged_total: summary.and_then(|summary| summary.charged_total()),
        });
    }
}

#[tokio::test]
async fn admission_lifecycle_and_slot_accounting_scenarios() {
    use super::stream_guard::StreamGuardLifecycle as _;
    use futures::FutureExt as _;
    use gents_loop::provider::completion::CachedInputTokensObservation;

    let (db, signer) = test_node().await;
    let node = db.node.clone();

    // Missing backend persists BackendGone cancelled terminal.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let context = test_context(&registry, "req-backend-gone", "missing").await;
        let request_doc_id = context.request_doc_id().to_owned();
        let error = registry
            .acquire_call_for_test(&context)
            .await
            .err()
            .expect("missing backend should reject without a permit");
        assert!(error.to_string().contains("BackendGone"));
        let rows = call_rows_for_backend(&node, &signer, "missing").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["backend_id"], "missing");
        assert_eq!(rows[0]["call_state"], "cancelled");
        assert_eq!(rows[0]["failure_reason"], "BackendGone");
        assert_eq!(rows[0]["node_did"], signer.node_did());
        assert_eq!(rows[0]["request_doc_id"], request_doc_id);
        assert_reconstructed_slot_count(&rows, "missing", 0);
    }

    // max_queue_depth=0 allows immediate permit and rejects saturated backend.
    {
        let backend = "backend-zero";
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(1, config(backend, 1, 0));
        let context = test_context(&registry, "req-zero", backend).await;
        let mut first = registry.acquire_call_for_test(&context).await.unwrap();
        let error = registry
            .acquire_call_for_test(&context)
            .await
            .err()
            .expect("saturated backend should reject without queue capacity");
        assert!(error.to_string().contains("QueueFull"));
        let rows = backend_call_rows(&node, &signer, backend, 2).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["call_state"], "running");
        assert_eq!(rows[1]["call_state"], "failed");
        assert_eq!(rows[1]["failure_reason"], "QueueFull");
        assert_reconstructed_slot_count(&rows, backend, 1);
        first.finish_success(None).await.unwrap();
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["call_state"], "completed");
        assert_eq!(rows[1]["call_state"], "failed");
        assert_eq!(rows[1]["failure_reason"], "QueueFull");
        assert_reconstructed_slot_count(&rows, backend, 0);
    }

    // Queued calls start in Tokio registration order after permit release.
    {
        let backend = "backend-ordered";
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(1, config(backend, 1, 2));
        let first_context = test_context(&registry, "req-ordered", backend).await;
        let second_context = first_context.clone();
        let mut first = registry
            .acquire_call_for_test(&first_context)
            .await
            .unwrap();
        let second_registry = registry.clone();
        let second = tokio::spawn(async move {
            let mut permit = second_registry
                .acquire_call_for_test(&second_context)
                .await
                .unwrap();
            permit.finish_success(None).await.unwrap();
        });
        let rows = backend_call_rows(&node, &signer, backend, 2).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["call_state"], "running");
        assert_eq!(rows[1]["call_state"], "queued");
        assert_eq!(
            running_slot_count_for_backend(&rows, backend),
            1,
            "the aggregate slot count is reconstructed from running InferenceCall rows; queued rows do not hold slots"
        );
        first.finish_success(None).await.unwrap();
        drop(first);
        second.await.unwrap();
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["call_state"], "completed");
        assert_eq!(rows[1]["call_state"], "completed");
        assert_eq!(rows[1]["queue_depth_at_enqueue"], 1);
        assert_eq!(
            running_slot_count_for_backend(&rows, backend),
            0,
            "terminal InferenceCall rows reconstruct zero held scheduler slots"
        );
    }

    // Cancelling a queued call terminalizes without holding a slot.
    {
        let backend = "backend-cancel";
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(1, config(backend, 1, 1));
        let running_context = test_context(&registry, "req-running-holder", backend).await;
        let queued_context = test_context(&registry, "req-queued-cancel", backend).await;
        let mut first = registry
            .acquire_call_for_test(&running_context)
            .await
            .unwrap();
        let queued_registry = registry.clone();
        let queued = tokio::spawn(async move {
            let _permit = queued_registry
                .acquire_call_for_test(&queued_context)
                .await
                .unwrap();
        });
        wait_for_request_call_state(&node, &signer, "req-queued-cancel", "queued").await;
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_reconstructed_slot_count(&rows, backend, 1);
        assert_eq!(state_count_for_backend(&rows, backend, "queued"), 1);

        queued.abort();
        let _ = queued.await;
        wait_for_request_call_state(&node, &signer, "req-queued-cancel", "cancelled").await;
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_reconstructed_slot_count(&rows, backend, 1);
        assert_eq!(state_count_for_backend(&rows, backend, "cancelled"), 1);

        first.finish_success(None).await.unwrap();
        drop(first);
        registry.drop_cleanup_idle().await;
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_reconstructed_slot_count(&rows, backend, 0);
        assert_eq!(state_count_for_backend(&rows, backend, "completed"), 1);
        assert_eq!(state_count_for_backend(&rows, backend, "cancelled"), 1);
    }

    // Explicit failure releases reconstructed slot.
    {
        let backend = "backend-explicit-fail";
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(1, config(backend, 1, 1));
        let context = test_context(&registry, "req-explicit-failure", backend).await;
        let mut permit = registry.acquire_call_for_test(&context).await.unwrap();
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_reconstructed_slot_count(&rows, backend, 1);
        permit.finish_failure("provider failed").await.unwrap();
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["call_state"], "failed");
        assert_eq!(rows[0]["failure_reason"], "provider failed");
        assert_reconstructed_slot_count(&rows, backend, 0);
    }

    // Repeated inference scope calls persist per-attempt rows.
    {
        let backend = "backend-retry-rows";
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(1, config(backend, 1, 1));
        let context = test_context(&registry, "req-retry-rows", backend).await;
        for outcome in [Err("transient one"), Err("transient two"), Ok(())] {
            let scoped = context.for_call(CallKind::Inference, 1);
            let mut permit = registry.acquire_call_for_test(&scoped).await.unwrap();
            match outcome {
                Ok(()) => permit.finish_success(None).await.unwrap(),
                Err(reason) => permit.finish_failure(reason).await.unwrap(),
            }
        }
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter()
                .map(|row| row["call_seq"].as_i64().expect("call_seq"))
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(
            rows.iter()
                .map(|row| row["call_state"].as_str().expect("call_state"))
                .collect::<Vec<_>>(),
            vec!["failed", "failed", "completed"]
        );
        assert_eq!(
            rows.iter()
                .map(|row| row["call_kind"].as_str().expect("call_kind"))
                .collect::<Vec<_>>(),
            vec!["inference", "inference", "inference"]
        );
        assert_reconstructed_slot_count(&rows, backend, 0);
    }

    // A graceful stop records the usage of a cancelled finalization
    // (`tla/DroppedPermitCleanup.tla`, `UncountedFinalizer`).
    {
        let backend = "stop-backend";
        let registry = TestRegistry::new(node.clone(), signer.clone());
        registry.reconcile_one(1, config(backend, 1, 1));
        let request_id = "req-stop-finalization";
        let context = test_context(&registry, request_id, backend).await;
        let usage = gents_protocol::usage::TokenUsage {
            input_tokens: Some(11),
            output_tokens: Some(7),
            provider_total_tokens: Some(18),
            final_response: true,
            ..Default::default()
        };
        let mut permit = registry.acquire_call_for_test(&context).await.unwrap();
        permit.mark_stream_success(
            Some(super::ProviderCallUsage(usage)),
            CachedInputTokensObservation::NotAvailable,
        );
        let finalizing = permit.finish_stream();
        assert!(
            registry.drop_cleanup_idle().now_or_never().is_none(),
            "the flush counts a finalizer from the moment it owns the permit"
        );
        let finalizer = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(finalizing));
        assert!(
            registry.drop_cleanup_idle().now_or_never().is_none(),
            "the flush counts a spawned finalizer that has not run"
        );
        drop(finalizer);
        registry.drop_cleanup_idle().await;
        let response = registry
            .access()
            .execute(&format!(
                r#"{{ InferenceCall(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ call_state prompt_tokens completion_tokens provider_total_tokens }} }}"#,
                gents_store::graphql::escape_graphql_string(request_id)
            ))
            .await
            .unwrap();
        let rows = response["data"]["InferenceCall"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["call_state"], "completed");
        assert_eq!(rows[0]["prompt_tokens"], 11);
        assert_eq!(rows[0]["completion_tokens"], 7);
        assert_eq!(rows[0]["provider_total_tokens"], 18);
    }
}

async fn pending_call(
    node: &Arc<EmbeddedNode>,
    request_id: &str,
    backend_id: &str,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> super::controller::PendingCallMetadata {
    let request = seeded_request(node, signer, request_id).await;
    super::controller::PendingCallMetadata {
        agent_signer: Some(signer.clone()),
        session_id: request.session_id,
        requester_did: request.requester_did,
        request_purpose: gents_protocol::request_admission::RequestPurpose::Normal,
        model_name: None,
        profile_id: None,
        max_rate_limit_wait: gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
        call_id: format!("call-{request_id}"),
        runtime_instance_id: "runtime-test".to_string(),
        request_id: request_id.to_string(),
        request_doc_id: request.doc_id,
        call_seq: 1,
        backend_id: backend_id.to_string(),
        agent_did: signer.did().to_string(),
        node_did: signer.node_did().to_string(),
        call_kind: CallKind::Inference,
        attempt: 1,
    }
}

fn call_state_for_request(rows: &[Value], request_id: &str) -> Option<String> {
    rows.iter()
        .find(|row| row.get("request_id").and_then(Value::as_str) == Some(request_id))
        .and_then(|row| row.get("call_state").and_then(Value::as_str))
        .map(ToOwned::to_owned)
}

struct WakeNotify(tokio::sync::Notify);

impl futures::task::ArcWake for WakeNotify {
    fn wake_by_ref(arc_self: &Arc<Self>) {
        arc_self.0.notify_one();
    }
}

async fn acquire_on(
    registry: &TestRegistry,
    request_id: &str,
    backend_id: &str,
) -> Result<super::permit::AdmissionPermit, super::AdmissionError> {
    let context = test_context(registry, request_id, backend_id).await;
    registry.acquire_call_for_test(&context).await
}

fn rewritten_connection(
    backend_id: &str,
    max_concurrent: usize,
    max_queue_depth: usize,
) -> BackendAdmissionConfig {
    let mut rewritten = config(backend_id, max_concurrent, max_queue_depth);
    rewritten.config_fingerprint =
        format!("{backend_id}:rotated:{max_concurrent}:{max_queue_depth}");
    rewritten
}

/// A provider every call reaches and fails.
fn counting_provider() -> gents_loop::test_support::scripted_provider::ScriptedProvider {
    gents_loop::test_support::scripted_provider::ScriptedProvider::responding(|_| {
        gents_loop::test_support::scripted_provider::Reply::provider_error("provider reached")
    })
}

fn ping() -> gents_loop::provider::completion::CompletionRequest {
    gents_loop::provider::completion::CompletionRequest {
        chat_history: vec![gents_protocol::message::Message::user("ping")],
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
        tool_choice: None,
        additional_params: None,
        output_schema: None,
    }
}

async fn attribution_of(
    node: &Arc<EmbeddedNode>,
    signer: &gents_store::identity::ManagedAgentSigner,
    request_id: &str,
) -> Option<String> {
    let value = agent_access(node, signer)
        .execute(&format!(
            r#"{{ InferenceCall(filter: {{request_id: {{_eq: "{}"}}}}) {{ backend_config_fingerprint }} }}"#,
            gents_store::graphql::escape_graphql_string(request_id)
        ))
        .await
        .ok()?;
    let response: query::QueryResponse = serde_json::from_value(value).ok()?;
    gents_store::graphql::rows::<Value>(&response, "InferenceCall")
        .ok()?
        .first()?
        .get("backend_config_fingerprint")?
        .as_str()
        .map(ToOwned::to_owned)
}

type ParkedCall = std::pin::Pin<
    Box<
        dyn std::future::Future<
                Output = Result<super::permit::AdmissionPermit, super::AdmissionError>,
            > + Send,
    >,
>;

async fn park_with_assigned_permit(
    node: &Arc<EmbeddedNode>,
    registry: &TestRegistry,
    backend: &'static str,
    request_id: &'static str,
    mut holder: super::permit::AdmissionPermit,
) -> ParkedCall {
    let parked_registry = registry.clone();
    let mut parked: ParkedCall =
        Box::pin(async move { acquire_on(&parked_registry, request_id, backend).await });
    // The test polls the parked call itself, so it can stop polling once the
    // permit is assigned; it polls again whenever the call's waker fires or
    // its InferenceCall rows change, never on a timer (TLA+ `WallClockBound`).
    let woken = Arc::new(WakeNotify(tokio::sync::Notify::new()));
    let waker = futures::task::waker(woken.clone());
    let mut cx = std::task::Context::from_waker(&waker);
    let mut changes =
        gents_store::subscription_source::subscribe_collections(node, ["InferenceCall"])
            .expect("observe InferenceCall");
    loop {
        assert!(parked.as_mut().poll(&mut cx).is_pending());
        let rows = call_rows(node, &registry.signer).await;
        if call_state_for_request(&rows, request_id).as_deref() == Some("queued") {
            break;
        }
        tokio::time::timeout(STALL_CEILING, async {
            tokio::select! {
                _ = woken.0.notified() => {}
                _ = changes.recv() => {}
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{request_id} stalled before queueing: {rows:?}"));
    }
    // A negative check without a settled point: nothing wakes a queued call
    // while its slot is held. Drain any wake left over from queueing and
    // verify `parked` stays pending for the settling window.
    let _ = tokio::time::timeout(Duration::from_millis(100), async {
        loop {
            woken.0.notified().await;
            assert!(
                parked.as_mut().poll(&mut cx).is_pending(),
                "a queued call must not wake to completion while its slot is held"
            );
        }
    })
    .await;
    assert!(parked.as_mut().poll(&mut cx).is_pending());
    holder.finish_success(None).await.unwrap();
    drop(holder);
    let pool = registry.pool_for_test(backend).unwrap();
    assert_eq!(
        pool.in_transit_for_test(),
        1,
        "the permit is assigned, not registered"
    );
    parked
}

#[tokio::test]
async fn admission_registry_resize_and_pool_lifecycle_scenarios() {
    use gents_loop::test_support::collect_stream::collect_stream;
    use std::future::Future;

    let (db, signer) = test_node().await;
    let node = db.node.clone();

    // Queued persist failure releases queue capacity.
    {
        let schemaless = Arc::new(
            EmbeddedNode::builder()
                .with_node_identity_did(signer.node_did())
                .build()
                .await
                .unwrap(),
        );
        assert!(schemaless
            .get_collection("InferenceCall")
            .unwrap()
            .is_none());
        let controller = super::controller::BackendAdmissionController::new(
            1,
            config("backend-queue-leak", 1, 1),
            super::controller::CapacityPool::open(1),
        );
        let held = controller
            .clone()
            .acquire(
                node.clone(),
                pending_call(&node, "req-leak-a", "backend-queue-leak", &signer).await,
                "backend-queue-leak:connection",
                gents_store::drop_cleanup::DropCleanup::current(),
                None,
                None,
            )
            .await
            .expect("first admission fills the only slot");
        let error = controller
            .clone()
            .acquire(
                schemaless,
                pending_call(&node, "req-leak-b", "backend-queue-leak", &signer).await,
                "backend-queue-leak:connection",
                gents_store::drop_cleanup::DropCleanup::current(),
                None,
                None,
            )
            .await
            .err()
            .expect("queued persist must fail without schemas");
        assert!(
            error
                .to_string()
                .contains("persisting InferenceCall failed"),
            "unexpected error: {error}"
        );
        assert_eq!(
            controller.pool.queue_waiters_for_test(),
            0,
            "persist failure leaked a queue-waiter unit"
        );
        let queued = tokio::spawn(controller.clone().acquire(
            node.clone(),
            pending_call(&node, "req-leak-c", "backend-queue-leak", &signer).await,
            "backend-queue-leak:connection",
            gents_store::drop_cleanup::DropCleanup::current(),
            None,
            None,
        ));
        wait_for_request_call_state(&node, &signer, "req-leak-c", "queued").await;
        drop(held);
        let permit = tokio::time::timeout(STALL_CEILING, queued)
            .await
            .expect("queued acquire must not hang")
            .expect("queued acquire task join")
            .expect("queue capacity must be available after the failed persist");
        drop(permit);
    }

    // Growing capacity repays owed permits first (Lean: `InferenceCall.Registry.Ledger.resize`).
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-grow-owed";
        registry.reconcile_one(1, config(backend, 3, 0));
        let mut held = Vec::new();
        for index in 0..3 {
            held.push(
                acquire_on(&registry, &format!("req-grow-{index}"), backend)
                    .await
                    .unwrap(),
            );
        }
        registry.reconcile_one(2, config(backend, 1, 0));
        let pool = registry.pool_for_test(backend).unwrap();
        assert_eq!((pool.held_for_test(), pool.owed_for_test()), (3, 2));

        registry.reconcile_one(3, config(backend, 2, 0));
        assert_eq!(
            (
                pool.held_for_test(),
                pool.owed_for_test(),
                pool.available_permits_for_test()
            ),
            (3, 1, 0),
            "growth pays owed permits before admitting"
        );
        registry.reconcile_one(4, config(backend, 5, 0));
        assert_eq!(
            (
                pool.held_for_test(),
                pool.owed_for_test(),
                pool.available_permits_for_test()
            ),
            (3, 0, 2)
        );
        for mut permit in held {
            permit.finish_success(None).await.unwrap();
        }
        assert_eq!(pool.available_permits_for_test(), 5);
    }

    // Abandoned assigned waiter cannot admit over capacity.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-abandoned-waiter";
        registry.reconcile_one(1, config(backend, 2, 2));
        let mut first = acquire_on(&registry, "req-abandon-1", backend)
            .await
            .unwrap();
        let mut second = acquire_on(&registry, "req-abandon-2", backend)
            .await
            .unwrap();
        let pool = registry.pool_for_test(backend).unwrap();

        first.finish_success(None).await.unwrap();
        drop(first);
        let parked = pool.take_unregistered_for_test();
        let mut waiting = Box::pin(parked.0.clone().acquire_owned());
        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(waiting.as_mut().poll(&mut cx).is_pending());
        drop(parked);
        assert_eq!(
            pool.in_transit_for_test(),
            1,
            "the permit is assigned, not registered"
        );

        registry.reconcile_one(2, config(backend, 1, 2));
        assert_eq!(pool.owed_for_test(), 1);
        drop(waiting);
        assert_eq!(
            pool.available_permits_for_test(),
            1,
            "Tokio returned the abandoned permit around the ledger"
        );

        let over_registry = registry.clone();
        let over =
            tokio::spawn(
                async move { acquire_on(&over_registry, "req-abandon-over", backend).await },
            );
        wait_for_request_call_state(&node, &signer, "req-abandon-over", "queued").await;
        assert_eq!(
            (
                pool.held_for_test(),
                pool.owed_for_test(),
                pool.available_permits_for_test()
            ),
            (1, 0, 0),
            "a permit taken under debt must not admit a call over capacity"
        );

        second.finish_success(None).await.unwrap();
        drop(second);
        let mut next = tokio::time::timeout(STALL_CEILING, over)
            .await
            .unwrap()
            .unwrap()
            .expect("the queued call is admitted once capacity frees");
        assert_eq!(pool.held_for_test(), 1);
        next.finish_success(None).await.unwrap();
    }

    // Backend removal fails queued and new calls clearly.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-removed";
        registry.reconcile_one(1, config(backend, 1, 1));
        let mut in_flight = acquire_on(&registry, "req-removed-holder", backend)
            .await
            .unwrap();
        let queued_registry = registry.clone();
        let queued = tokio::spawn(async move {
            acquire_on(&queued_registry, "req-removed-waiter", backend).await
        });
        wait_for_request_call_state(&node, &signer, "req-removed-waiter", "queued").await;

        registry.reconcile(2, &RapidHashMap::new());
        let queued_error = tokio::time::timeout(STALL_CEILING, queued)
            .await
            .expect("closing the pool must wake queued calls")
            .unwrap()
            .err()
            .expect("a removed backend must not admit its queued calls");
        assert!(
            queued_error.to_string().contains("BackendGone"),
            "{queued_error}"
        );
        let new_error = acquire_on(&registry, "req-removed-new", backend)
            .await
            .err()
            .expect("a removed backend must not admit new calls");
        assert!(
            new_error.to_string().contains(&format!(
                "BackendGone: backend admission controller is not active for backend {backend}"
            )),
            "{new_error}"
        );

        in_flight.finish_success(None).await.unwrap();
        drop(in_flight);
        let rows = call_rows_for_backend(&node, &signer, backend).await;
        assert_eq!(
            call_state_for_request(&rows, "req-removed-holder").as_deref(),
            Some("completed")
        );
        assert_eq!(
            call_state_for_request(&rows, "req-removed-waiter").as_deref(),
            Some("cancelled")
        );
        assert_eq!(
            call_state_for_request(&rows, "req-removed-new").as_deref(),
            Some("cancelled")
        );
    }

    // Rotation keeps in-progress calls on their own connection.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-connection-change";
        registry.reconcile_one(1, config(backend, 1, 2));
        let old_connection = format!("{backend}:connection");
        let new_connection = format!("{backend}:rotated-connection");
        let mut holder = acquire_on(&registry, "req-connection-holder", backend)
            .await
            .unwrap();

        let old_calls = counting_provider();
        let mut old_model = super::client::AdmittedCompletionModel::new(
            old_calls.clone(),
            registry.registry.clone(),
            old_connection.as_str(),
            gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
        );
        old_model.agent_signer = Some(signer.clone());
        let old_context = gents_loop::provider_call::ProviderCall {
            admission: Some(test_context(&registry, "req-connection-old", backend).await),
            ..Default::default()
        };
        let old_call = tokio::spawn(async move {
            collect_stream(&old_model, &ping(), &old_context)
                .await
                .map(|_| ())
        });
        wait_for_request_call_state(&node, &signer, "req-connection-old", "queued").await;

        registry.reconcile_one(2, rewritten_connection(backend, 1, 2));
        let new_calls = counting_provider();
        let mut new_model = super::client::AdmittedCompletionModel::new(
            new_calls.clone(),
            registry.registry.clone(),
            new_connection.as_str(),
            gents_loop::provider_limit::LONG_RATE_LIMIT_WAIT,
        );
        new_model.agent_signer = Some(signer.clone());
        let new_context = gents_loop::provider_call::ProviderCall {
            admission: Some(test_context(&registry, "req-connection-new", backend).await),
            ..Default::default()
        };
        let new_call = tokio::spawn(async move {
            collect_stream(&new_model, &ping(), &new_context)
                .await
                .map(|_| ())
        });
        wait_for_request_call_state(&node, &signer, "req-connection-new", "queued").await;

        holder.finish_success(None).await.unwrap();
        drop(holder);
        for call in [old_call, new_call] {
            let result = tokio::time::timeout(STALL_CEILING, call)
                .await
                .unwrap()
                .unwrap();
            assert!(result.unwrap_err().to_string().contains("provider reached"));
        }
        assert_eq!(old_calls.calls(), 1);
        assert_eq!(new_calls.calls(), 1);
        assert_eq!(
            attribution_of(&node, &signer, "req-connection-old").await,
            Some(old_connection)
        );
        assert_eq!(
            attribution_of(&node, &signer, "req-connection-new").await,
            Some(new_connection)
        );
        assert_eq!(registry.pool_for_test(backend).unwrap().held_for_test(), 0);
    }

    // Permit assigned before close is rejected after close.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-close-transit";
        registry.reconcile_one(1, config(backend, 1, 1));
        let pool = registry.pool_for_test(backend).unwrap();
        let holder = acquire_on(&registry, "req-close-holder", backend)
            .await
            .unwrap();
        let parked =
            park_with_assigned_permit(&node, &registry, backend, "req-close-parked", holder).await;
        let mut unavailable = config(backend, 1, 1);
        unavailable.measured_unhealthy = true;
        registry.reconcile_one(2, unavailable);

        let error = tokio::time::timeout(STALL_CEILING, parked)
            .await
            .unwrap()
            .err()
            .expect("a closed backend must not admit a permit assigned before close");
        assert!(error.to_string().contains("BackendGone"), "{error}");
        assert_eq!(pool.held_for_test(), 0);
    }

    // Permit assigned before outage is not admitted after reopen.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-retired-transit";
        registry.reconcile_one(1, config(backend, 1, 1));
        let holder = acquire_on(&registry, "req-retired-holder", backend)
            .await
            .unwrap();
        let parked =
            park_with_assigned_permit(&node, &registry, backend, "req-retired-parked", holder)
                .await;
        let mut unavailable = config(backend, 1, 1);
        unavailable.measured_unhealthy = true;
        registry.reconcile_one(2, unavailable);
        registry.reconcile_one(3, config(backend, 1, 1));
        let pool = registry.pool_for_test(backend).unwrap();
        let mut current = acquire_on(&registry, "req-retired-current", backend)
            .await
            .unwrap();

        let error = tokio::time::timeout(STALL_CEILING, parked)
            .await
            .unwrap()
            .err()
            .expect("a pre-outage waiter must not be admitted over capacity");
        assert!(error.to_string().contains("BackendGone"), "{error}");
        assert_eq!((pool.held_for_test(), pool.owed_for_test()), (1, 0));
        current.finish_success(None).await.unwrap();
    }

    // Registration rechecks open pool and current semaphore.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-register-linearization";
        let mut down = config(backend, 1, 1);
        down.measured_unhealthy = true;

        registry.reconcile_one(1, config(backend, 1, 1));
        let pool = registry.pool_for_test(backend).unwrap();
        let taken = pool.take_unregistered_for_test();
        registry.reconcile_one(2, down.clone());
        assert!(pool.register_for_test(taken).is_err());
        assert_eq!(pool.held_for_test(), 0);

        registry.reconcile_one(3, config(backend, 2, 1));
        let pool = registry.pool_for_test(backend).unwrap();
        let mut survivor = acquire_on(&registry, "req-register-survivor", backend)
            .await
            .unwrap();
        let taken = pool.take_unregistered_for_test();
        registry.reconcile_one(4, down);
        registry.reconcile_one(5, config(backend, 2, 1));
        assert!(Arc::ptr_eq(
            &pool,
            &registry.pool_for_test(backend).unwrap()
        ));
        let mut current = acquire_on(&registry, "req-register-current", backend)
            .await
            .unwrap();
        assert_eq!(pool.held_for_test(), 2);
        assert!(
            matches!(pool.register_for_test(taken), Ok(None)),
            "a retired permit must acquire a current slot again"
        );
        assert_eq!((pool.held_for_test(), pool.owed_for_test()), (2, 0));
        survivor.finish_success(None).await.unwrap();
        drop(survivor);
        current.finish_success(None).await.unwrap();
        drop(current);

        let taken = pool.take_unregistered_for_test();
        registry.reconcile(6, &RapidHashMap::new());
        assert!(registry.pool_for_test(backend).is_none());
        registry.reconcile_one(7, config(backend, 1, 1));
        let fresh_pool = registry.pool_for_test(backend).unwrap();
        assert!(pool.register_for_test(taken).is_err());
        assert_eq!((pool.held_for_test(), fresh_pool.held_for_test()), (0, 0));
    }

    // Transit permit of a pruned pool cannot admit.
    {
        let registry = TestRegistry::new(node.clone(), signer.clone());
        let backend = "backend-pruned-transit";
        registry.reconcile_one(1, config(backend, 1, 1));
        let old_pool = registry.pool_for_test(backend).unwrap();
        let holder = acquire_on(&registry, "req-pruned-holder", backend)
            .await
            .unwrap();
        let parked =
            park_with_assigned_permit(&node, &registry, backend, "req-pruned-parked", holder).await;
        registry.reconcile(2, &RapidHashMap::new());
        assert!(
            registry.pool_for_test(backend).is_none(),
            "a closed pool with no held permits is pruned"
        );
        registry.reconcile_one(3, config(backend, 1, 1));
        let new_pool = registry.pool_for_test(backend).unwrap();
        assert!(!Arc::ptr_eq(&old_pool, &new_pool));

        let error = tokio::time::timeout(STALL_CEILING, parked)
            .await
            .unwrap()
            .err()
            .expect("a pruned pool must not admit its transit permit");
        assert!(error.to_string().contains("BackendGone"), "{error}");
        assert_eq!((old_pool.held_for_test(), new_pool.held_for_test()), (0, 0));
        let mut fresh = acquire_on(&registry, "req-pruned-fresh", backend)
            .await
            .unwrap();
        assert_eq!(new_pool.held_for_test(), 1);
        fresh.finish_success(None).await.unwrap();
    }
}
