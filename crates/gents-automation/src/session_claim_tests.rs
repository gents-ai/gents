use defra_node::Node as EmbeddedNode;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequest;
use gents_session::request::lifecycle::claim::*;
use gents_session::request::lifecycle::{
    ClaimOutcome, ExecutionOrigin, LocalLifecycleState, RequestLifecycle,
};
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::{
    fixture_agent, fixture_agent_access, fixture_agent_did, fixture_root, FIXTURE_AGENT_NONCE,
};
use std::sync::Arc;

fn test_node_did() -> String {
    use gents_store::identity::NodeIdentity as _;
    fixture_root().did().to_owned()
}

const TEST_BACKEND_ID: &str = "backend-order";

async fn test_node() -> (gents_store::test_support::TestStore, Arc<EmbeddedNode>) {
    let db = crate::triggers::callback::test_node_builder("test-node").await;
    let node = db.node.clone();
    crate::triggers::callback::seed_test_agent(&node, &test_node_did()).await;
    (db, node)
}

fn root_access(node: &Arc<EmbeddedNode>) -> gents_store::config_client::ConfigAccess {
    gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(test_node_did()).unwrap(),
    )
}

async fn load_agent_goal(
    node: &Arc<EmbeddedNode>,
    session: &str,
) -> anyhow::Result<Option<gents_observe::goal::GoalDocument>> {
    fixture_agent_access(node, FIXTURE_AGENT_NONCE)
        .transact_readonly("test.claim_agent_goal", |txn| {
            Box::pin(async move {
                gents_observe::goal::load_canonical_goal_in_txn(txn, &test_node_did(), session)
                    .await
            })
        })
        .await
}

async fn ensure_agent_session(
    node: &Arc<EmbeddedNode>,
    session: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> anyhow::Result<()> {
    fixture_agent_access(node, FIXTURE_AGENT_NONCE)
        .transact_write("test.claim_agent_session", |txn| {
            Box::pin(async move {
                gents_session::session::ensure_session_in_txn(
                    txn,
                    gents_session::session::NewAgentSession {
                        session_id: session,
                        node_did,
                        agent_did: &fixture_agent_did(FIXTURE_AGENT_NONCE),
                        requester_did,
                        title: None,
                        provenance: None,
                        created_at: "2026-09-01T00:00:00Z",
                    },
                )
                .await
                .map(|_| ())
            })
        })
        .await
}

fn test_lifecycle(
    node: Arc<EmbeddedNode>,
    request: AgentRequest,
    deadline_duration_secs: u64,
    execution_origin: ExecutionOrigin,
    backend_id: &str,
) -> RequestLifecycle {
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        node,
        request,
        deadline_duration_secs,
        execution_origin,
        backend_id,
    );
    let agent = fixture_agent(FIXTURE_AGENT_NONCE);
    lifecycle
        .bind_managed_agent(agent.as_ref())
        .expect("bind the fixture managed Agent signer");
    lifecycle
}

async fn insert_pending_request(
    node: &Arc<EmbeddedNode>,
    request_id: &str,
    session_id: &str,
    created_at: &str,
    input: Option<&gents_protocol::request_input::RequestInput>,
    execution_origin: &str,
) -> AgentRequest {
    insert_pending_request_with_trigger(
        node,
        &test_node_did(),
        request_id,
        session_id,
        created_at,
        input,
        execution_origin,
        None,
    )
    .await
}

async fn insert_pending_request_for_owner(
    node: &Arc<EmbeddedNode>,
    owner: &str,
    request_id: &str,
    session_id: &str,
    created_at: &str,
    input: Option<&gents_protocol::request_input::RequestInput>,
    execution_origin: &str,
) -> AgentRequest {
    insert_pending_request_with_trigger(
        node,
        owner,
        request_id,
        session_id,
        created_at,
        input,
        execution_origin,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn insert_pending_request_with_trigger(
    node: &Arc<EmbeddedNode>,
    owner: &str,
    request_id: &str,
    session_id: &str,
    created_at: &str,
    input: Option<&gents_protocol::request_input::RequestInput>,
    execution_origin: &str,
    caused_by_trigger_id: Option<&str>,
) -> AgentRequest {
    let escaped_owner = escape_graphql_string(owner);
    let escaped_request_id = escape_graphql_string(request_id);
    let escaped_session_id = escape_graphql_string(session_id);
    let escaped_created_at = escape_graphql_string(created_at);
    let input_literal =
        gents_protocol::graphql::graphql_input_literal(&serde_json::to_value(input).unwrap())
            .unwrap();
    let escaped_execution_origin = escape_graphql_string(execution_origin);
    let trigger_field = caused_by_trigger_id
        .map(|trigger_id| {
            format!(
                r#"caused_by_trigger_id: "{}","#,
                escape_graphql_string(trigger_id)
            )
        })
        .unwrap_or_default();
    let escaped_agent_did = escape_graphql_string(&fixture_agent_did(FIXTURE_AGENT_NONCE));
    let mutation = format!(
        r#"mutation {{
                create_AgentRequest(input: {{
                    request_id: "{escaped_request_id}",
                    purpose: "normal",
                    node_did: "{escaped_owner}",
                    agent_did: "{escaped_agent_did}",
                    session_id: "{escaped_session_id}",
                    {trigger_field}
                    retry_parent_request: "",
                    retry_root_request: "{escaped_request_id}",
                    superseded_by_request: "",
                    content: "same-session request",
                    input: {input_literal},
                    lifecycle_state: "pending",
                    backend_id: "",
                    execution_origin: "{escaped_execution_origin}",
                    failure_reason: "",
                    created_at: "{escaped_created_at}",
                    retry_count: 0,
                    request_hop: 0
                }}) {{ {fields} }}
            }}"#,
        fields = gents_protocol::row::AGENT_REQUEST_FIELDS,
    );
    let agent = identity::Did::new(fixture_agent_did(FIXTURE_AGENT_NONCE)).unwrap();
    root_access(node)
        .transact_write("test.insert_pending_request", |txn| {
            let mutation = &mutation;
            let agent = &agent;
            Box::pin(async move {
                let response = txn
                    .execute_local_response(
                        &gents_store::test_support::filed_rows_in_txn(txn, mutation).await,
                    )
                    .await?;
                let request =
                    gents_session::request::watcher::agent_request_from_mutation_response(
                        &response,
                        "create_AgentRequest",
                    )?
                    .ok_or_else(|| anyhow::anyhow!("created request receipt missing"))?;
                txn.add_actor_relationship("AgentRequest", &request.doc_id, "working_agent", agent)
                    .await?;
                let session =
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn, owner, session_id,
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("the request's session is not visible"))?;
                let opened_here = txn
                    .documents_owned_by_actor("AgentSession", std::slice::from_ref(&session.doc_id))
                    .await?
                    .contains(&session.doc_id);
                if opened_here {
                    gents_session::test_support::grant_session_worker_in_txn(
                        txn, owner, session_id, agent,
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(request)
            })
        })
        .await
        .unwrap()
}

async fn seed_trigger_fires(node: &Arc<EmbeddedNode>, receipts: Vec<serde_json::Value>) {
    fixture_agent_access(node, FIXTURE_AGENT_NONCE)
        .transact_write("test.seed_trigger_fires", |txn| {
            let receipts = receipts.clone();
            Box::pin(async move {
                for receipt in receipts {
                    txn.execute_with_variables(
                        "mutation($input: TriggerFireMutationInputArg!) { create_TriggerFire(input: $input) { _docID } }",
                        &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "TriggerFire", serde_json::json!(receipt)).await}),
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

async fn durable_request_row(
    node: &Arc<EmbeddedNode>,
    doc_id: &str,
) -> gents_protocol::row::AgentRequestRow {
    let doc_id = escape_graphql_string(doc_id);
    let response = fixture_agent_access(node, FIXTURE_AGENT_NONCE)
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc_id}" }} }}, limit: 1) {{ {} lifecycle_state }} }}"#,
            gents_protocol::row::AGENT_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap()
}

async fn create_fixture_request(
    access: &gents_store::config_client::ConfigAccess,
    mutation: &str,
) -> String {
    access
        .transact_write("test.fixture_signed_request", |txn| {
            Box::pin(async move {
                let filed = gents_store::test_support::filed_rows_in_txn(txn, mutation).await;
                let response = txn.execute(&filed).await?;
                let doc = gents_store::graphql::created_doc_id(&response, "AgentRequest")?;
                txn.add_actor_relationship(
                    "AgentRequest",
                    &doc,
                    "working_agent",
                    &identity::Did::new(fixture_agent_did(FIXTURE_AGENT_NONCE))?,
                )
                .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap()
}

async fn signed_background_claim_fixture(
    node: &Arc<EmbeddedNode>,
    session: &str,
    prefix: &str,
) -> (AgentRequest, String) {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    };
    use gents_protocol::request_input::{QueuePolicy, QueueSource, RequestQueue};
    let access = root_access(node);
    let agent = fixture_agent_access(node, FIXTURE_AGENT_NONCE);
    let identity = fixture_agent(FIXTURE_AGENT_NONCE);
    let identity = identity.as_ref();
    let (node_did, agent_did) = (test_node_did(), fixture_agent_did(FIXTURE_AGENT_NONCE));
    ensure_agent_session(node, session, &node_did, Some(&agent_did))
        .await
        .unwrap();
    let mut parent = AgentRequestCreate::base(
        RequestPurpose::Normal,
        format!("{prefix}-parent"),
        RequestScope::new(&node_did, &agent_did, &agent_did, session),
        "Prior work",
        "interactive",
        "2026-10-21T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(&agent_did),
    );
    gents_session::request::admission::sign_agent_request_create(identity, &mut parent)
        .await
        .unwrap();
    let parent_doc = create_fixture_request(&access, &parent.graphql_mutation().unwrap()).await;
    agent
        .write(
            "test.snapshot_finished_parent",
            &format!(
                "mutation {{update_AgentRequest(docID: \"{}\", input: {{lifecycle_state: \"completed\"}}) {{_docID}}}}",
                escape_graphql_string(&parent_doc)
            ),
        )
        .await
        .unwrap();
    let mut wake = AgentRequestCreate::base(
        RequestPurpose::Normal,
        format!("{prefix}-wake"),
        RequestScope::new(&node_did, &agent_did, &agent_did, session),
        "Review background results",
        "scheduled",
        "2026-10-21T00:00:01Z",
        AgentRequestAdmissionRecord::runtime_local_control(&agent_did, &parent.request_id),
    );
    wake.input.queue = Some(RequestQueue {
        delivery: Default::default(),
        position: None,
        source: QueueSource::BackgroundCompletion,
        policy: QueuePolicy::Coalesce,
        key: Some(format!("background_completion:{session}")),
        queued_after_request_id: Some(parent.request_id.clone()),
        interrupted_request_id: None,
        background_completion_wake_version: Some(1),
    });
    wake.caused_by_parent_request_id = Some(parent.request_id);
    wake.caused_by_parent_request_doc_id = Some(parent_doc.clone());
    gents_session::request::admission::sign_agent_request_create(identity, &mut wake)
        .await
        .unwrap();
    let doc = create_fixture_request(&access, &wake.graphql_mutation().unwrap()).await;
    let response = agent
        .execute(&format!(
            "{{AgentRequest(filter: {{_docID: {{_eq: \"{}\"}}}}) {{{}}}}}",
            escape_graphql_string(&doc),
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
    gents_store::identity::request_receipt::verify_request_receipt_signature(&row).unwrap();
    (row.try_into().unwrap(), parent_doc)
}

#[nuclei::test]
async fn serial_claim_considers_active_owner_requests_across_pages() {
    let (_db, node) = test_node().await;
    for (case_idx, case) in gents_lean_vocab::families::trigger_delivery_queue_paged_claims::cases()
        .into_iter()
        .enumerate()
    {
        let trigger_id = format!("serial-trigger-{case_idx}");
        let identity = |source_doc_id: &str| gents_protocol::trigger_delivery::FireIdentity {
            owner_did: test_node_did(),
            trigger_id: trigger_id.clone(),
            source_collection: "Work".into(),
            source_doc_id: source_doc_id.into(),
        };
        let first_identity = identity(&format!("serial-first-source-{case_idx}"));
        let next_identity = identity(&format!("serial-next-source-{case_idx}"));
        let mut cohort = vec![
            (
                first_identity.clone(),
                format!("serial-first-session-{case_idx}"),
            ),
            (
                next_identity.clone(),
                format!("serial-next-session-{case_idx}"),
            ),
        ];
        cohort.extend((0..63).map(|index| {
            (
                identity(&format!("serial-later-source-{case_idx}-{index}")),
                format!("serial-later-session-{case_idx}-{index}"),
            )
        }));
        let first = insert_pending_request_with_trigger(
            &node,
            &first_identity.owner_did,
            &first_identity.request_id(),
            &format!("serial-first-session-{case_idx}"),
            "2026-01-01T00:00:00Z",
            None,
            "scheduled",
            Some(first_identity.trigger_id.as_str()),
        )
        .await;
        let next = insert_pending_request_with_trigger(
            &node,
            &next_identity.owner_did,
            &next_identity.request_id(),
            &format!("serial-next-session-{case_idx}"),
            "2026-01-01T00:00:01Z",
            None,
            "scheduled",
            Some(next_identity.trigger_id.as_str()),
        )
        .await;
        for (identity, session_id) in cohort.iter().skip(2) {
            insert_pending_request_with_trigger(
                &node,
                &identity.owner_did,
                &identity.request_id(),
                session_id,
                "2026-01-01T00:00:02Z",
                None,
                "scheduled",
                Some(identity.trigger_id.as_str()),
            )
            .await;
        }
        let receipts = cohort
            .iter()
            .map(|(identity, session_id)| {
                serde_json::json!({
                    "fire_key": identity.fire_key(),
                    "owner_did": identity.owner_did.as_str(),
                    "trigger_id": identity.trigger_id.as_str(),
                    "source_collection": identity.source_collection.as_str(),
                    "source_doc_id": identity.source_doc_id.as_str(),
                    "request_id": identity.request_id(),
                    "session_id": session_id,
                    "task_id": "serial-task",
                    "queued_serial": true,
                    "emit_outcome": false,
                    "created_at": "2026-01-01T00:00:00Z"
                })
            })
            .collect::<Vec<_>>();
        seed_trigger_fires(&node, receipts).await;

        let request = match case.input.identity.source_doc_id.as_str() {
            "a" => &first,
            "b" => &next,
            other => panic!("the serial cohort has no fire for modeled document {other}"),
        };
        let allowed = fixture_agent_access(&node, FIXTURE_AGENT_NONCE)
            .transact_write("test.serial_claim_trigger_cohort", |txn| {
                Box::pin(async move {
                    gents_session::request::lifecycle::query::claim_queue_allows(txn, request).await
                })
            })
            .await
            .unwrap();
        case.check(
            gents_lean_vocab::families::trigger_delivery_queue_paged_claims::QueueClaimOutput {
                can_claim: allowed,
            },
        );
    }
}

#[nuclei::test]
async fn background_claim_keeps_fork_imports_out_of_notification_input() {
    let (_db, node) = test_node().await;
    let (node_did, agent_did) = (test_node_did(), fixture_agent_did(FIXTURE_AGENT_NONCE));
    let agent = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
    let session_id = "background-import-snapshot";
    let origin_key = "background-completion-notification:owned:tool";
    let (request, source_doc) = signed_background_claim_fixture(&node, session_id, "import").await;
    gents_session::session::import_history_observation_as(
        &agent,
        gents_session::session::HistoryObservation {
            request_id: &source_doc,
            session_id,
            node_did: &node_did,
            requester_did: Some(&agent_did),
            text: "notification",
            message_key_suffix: origin_key,
            sequence: 1,
            tool_call: None,
        },
    )
    .await;
    let response = agent
        .execute(&format!(
            "{{ AgentMessage(filter: {{ message_key: {{ _eq: \"{}\" }} }}) {{ {} }} }}",
            escape_graphql_string(origin_key),
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS
        ))
        .await
        .unwrap();
    let origin = gents_protocol::output::rows::decode_transcript_message_row(
        &response["data"]["AgentMessage"][0],
    )
    .unwrap();
    let mut imported = origin.message;
    imported.message_key = "background-completion-notification:imported:tool".to_owned();
    imported.request_doc_id = None;
    imported.publication = gents_protocol::output::MessagePublication::Fork {
        origin_message_doc_id: origin.doc_id,
    };
    imported.sequence = 2;
    agent
        .transact_write("test.claim.import", |txn| {
            let imported = imported.clone();
            Box::pin(async move {
                txn.execute_with_variables(
                    gents_protocol::output::rows::CREATE_AGENT_MESSAGE_MUTATION,
                    &gents_store::config_client::session_children::fork_message_bound_variables(
                        txn, &imported,
                    )
                    .await?,
                )
                .await
                .map_err(anyhow::Error::from)
            })
        })
        .await
        .unwrap();
    let doc_id = request.doc_id.clone();
    let mut lifecycle = test_lifecycle(
        node.clone(),
        request,
        60,
        ExecutionOrigin::Scheduled,
        TEST_BACKEND_ID,
    );
    assert_eq!(
        lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );
    let response = agent
        .execute(&format!(
            "{{ AgentRequest(filter: {{ _docID: {{ _eq: \"{}\" }} }}) {{ background_completion_notification_keys_json }} }}",
            escape_graphql_string(&doc_id)
        ))
        .await
        .unwrap();
    let keys: Vec<String> = serde_json::from_str(
        response["data"]["AgentRequest"][0]["background_completion_notification_keys_json"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    gents_lean_vocab::snapshot().await;
    let [contract] = gents_lean_vocab::families::contracts_wake_input_claimed_keys::cases()
        .try_into()
        .unwrap_or_else(|_| panic!("the imported-notification scenario replays one modeled wake"));
    let modeled = [
        (origin_key, "a"),
        (
            "background-completion-notification:imported:tool",
            "imported",
        ),
    ];
    contract.check(
        keys.iter()
            .map(|key| {
                modeled
                    .iter()
                    .find(|(native, _)| native == key)
                    .map(|(_, modeled)| (*modeled).to_owned())
                    .unwrap_or_else(|| panic!("claimed an unmodeled notification key {key}"))
            })
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        lifecycle.background_completion_input_through_sequence(),
        Some(2)
    );
    drop(lifecycle);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn session_claim_ordering_goal_assignment_and_budget_scenarios() {
    let (_db, node) = test_node().await;
    let (node_did, agent_did) = (test_node_did(), fixture_agent_did(FIXTURE_AGENT_NONCE));
    let agent = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);

    // Durable claim and begin use real owners without arming local renewal.
    {
        let request = insert_pending_request(
            &node,
            "durable-claim",
            "durable-session",
            "2023-11-14T22:13:25Z",
            None,
            "interactive",
        )
        .await;
        let doc_id = request.doc_id.clone();
        let mut lifecycle = test_lifecycle(
            node.clone(),
            request,
            60,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        lifecycle.set_execution_lease_duration(std::time::Duration::from_secs(5));
        let now = chrono::DateTime::parse_from_rfc3339("2023-11-14T22:13:25Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let DurableClaimOutcome::Claimed(receipt) = lifecycle
            .claim_pending_durable_with_inputs(|| now, || (now, "lean-generation-7".into()))
            .await
            .unwrap()
        else {
            panic!("fresh request was not durably claimed")
        };
        assert_eq!(receipt.request.doc_id, doc_id);
        assert_eq!(receipt.execution_generation, "lean-generation-7");
        assert_eq!(receipt.lease_ms, 5_000);
        assert_eq!(lifecycle.state, LocalLifecycleState::Pending);
        assert!(!lifecycle.holds_execution_lease());
        assert!(!lifecycle.holds_renewal_task());

        let claimed = durable_request_row(&node, &doc_id).await;
        assert_eq!(
            claimed.lifecycle_state,
            Some(RequestLifecycleState::Claimed)
        );
        assert_eq!(
            claimed.execution_generation.as_deref(),
            Some("lean-generation-7")
        );
        assert_eq!(
            claimed.execution_lease_expires_at.as_deref(),
            Some("2023-11-14T22:13:30+00:00")
        );
        RequestLifecycle::begin_owned_execution_at_with_access(
            &agent,
            &doc_id,
            "lean-generation-7",
            || now,
        )
        .await
        .unwrap();
        RequestLifecycle::begin_owned_execution_at_with_access(
            &agent,
            &doc_id,
            "lean-generation-7",
            || now + chrono::Duration::seconds(1),
        )
        .await
        .unwrap();
        assert_eq!(
            durable_request_row(&node, &doc_id).await.lifecycle_state,
            Some(RequestLifecycleState::Processing)
        );
        assert!(
            RequestLifecycle::begin_owned_execution_at_with_access(
                &agent,
                &doc_id,
                "lean-generation-7",
                || now + chrono::Duration::seconds(6),
            )
            .await
            .is_err(),
            "expired replay must not acknowledge ownership"
        );
    }

    // Claim queue uses arrival order and scopes sessions to owner.
    {
        let _foreign = insert_pending_request_for_owner(
            &node,
            "did:test:foreign-owner",
            "foreign-first",
            "shared-session-id",
            "2025-01-01T00:00:00Z",
            None,
            "interactive",
        )
        .await;
        let first = insert_pending_request(
            &node,
            "z-first",
            "shared-session-id",
            "2026-01-02T00:00:00Z",
            None,
            "interactive",
        )
        .await;
        let second = insert_pending_request(
            &node,
            "a-second",
            "shared-session-id",
            "2026-01-01T00:00:00Z",
            None,
            "interactive",
        )
        .await;
        for index in 0..63 {
            insert_pending_request(
                &node,
                &format!("session-later-{index}"),
                "shared-session-id",
                "2026-01-01T00:00:02Z",
                None,
                "interactive",
            )
            .await;
        }
        for (request, expected) in [(&first, true), (&second, false)] {
            let allowed = agent
                .transact_write("test.claim_queue_arrival_order", |txn| {
                    Box::pin(async move {
                        gents_session::request::lifecycle::query::claim_queue_allows(txn, request)
                            .await
                    })
                })
                .await
                .unwrap();
            assert_eq!(allowed, expected);
        }
    }

    // Queued task goal changes only when its request claims.
    for (variant, (stopped, task_budget)) in [
        (false, None),
        (false, Some(50)),
        (true, None),
        (true, Some(50)),
    ]
    .into_iter()
    .enumerate()
    {
        let session = format!("task-goal-session-{variant}");
        ensure_agent_session(&node, &session, &node_did, None)
            .await
            .unwrap();
        let original = gents_observe::goal::seed_goal_from_access(
            &agent,
            &node_did,
            &session,
            Some("finish original work"),
            Some(gents_protocol::goal_status::GoalStatus::Active),
            Some(Some(100)),
            None,
        )
        .await
        .unwrap();
        let first = insert_pending_request(
            &node,
            &format!("prior-request-{variant}"),
            &session,
            "2026-01-01T00:00:00Z",
            None,
            "interactive",
        )
        .await;
        let first_doc_id = first.doc_id.clone();
        let second = insert_pending_request_with_trigger(
            &node,
            &node_did,
            &format!("task-request-{variant}"),
            &session,
            "2026-01-01T00:00:01Z",
            None,
            "interactive",
            Some(&format!("task-goal-trigger-{variant}")),
        )
        .await;
        let assigned_doc_id = second.doc_id.clone();
        seed_trigger_fires(
            &node,
            vec![serde_json::json!({
                "fire_key": format!("task-goal-fire-{variant}"), "owner_did": node_did,
                "task_id": "goal-task", "created_at": "2026-01-01T00:00:01Z",
                "trigger_id": format!("task-goal-trigger-{variant}"), "source_collection": "Work",
                "source_doc_id": format!("assignment-{variant}"), "request_id": second.request_id,
                "session_id": session, "queued_serial": true, "emit_outcome": false,
                "goal_id": original.goal_id, "goal_objective": "perform next assignment",
                "goal_token_budget": task_budget, "goal_assignment_applied": false,
            })],
        )
        .await;
        let mut first_lifecycle = test_lifecycle(
            node.clone(),
            first,
            60,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        let mut second_lifecycle = test_lifecycle(
            node.clone(),
            second,
            60,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        let now = chrono::Utc::now();
        assert!(first_lifecycle
            .claim_pending_durable_with_inputs(|| now, || (now, "first".into()))
            .await
            .unwrap()
            .was_claimed());
        assert!(matches!(
            second_lifecycle
                .claim_pending_durable_with_inputs(|| now, || (now, "second".into()))
                .await
                .unwrap(),
            DurableClaimOutcome::NotClaimed(ClaimOutcome::Queued)
        ));
        let unchanged = load_agent_goal(&node, &session).await.unwrap().unwrap();
        assert_eq!(unchanged.objective, original.objective);
        assert_eq!(
            unchanged.continuation_sequence(),
            original.continuation_sequence()
        );
        let finish = format!(
            r#"mutation {{
            update_AgentRequest(filter: {{_docID: {{_eq: "{}"}}}}, input: {{lifecycle_state: "completed"}}) {{_docID}}
            create_InferenceCall(input: {{call_id: "prior-usage-{variant}", request_doc_id: "{}", request_id: "prior-request-{variant}", node_did: "{}", backend_id: "test-backend", call_state: "completed", prompt_tokens: 100, completion_tokens: 0}}) {{_docID}}
        }}"#,
            escape_graphql_string(&first_doc_id),
            escape_graphql_string(&first_doc_id),
            node_did,
        );
        agent
            .transact_write("test.finish_prior_assignment", |txn| {
                let finish = &finish;
                Box::pin(async move {
                    txn.execute(&gents_store::test_support::filed_rows_in_txn(txn, finish).await)
                        .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        if stopped {
            gents_observe::goal::seed_goal_from_access(
                &agent,
                &node_did,
                &session,
                None,
                Some(gents_protocol::goal_status::GoalStatus::Complete),
                None,
                None,
            )
            .await
            .unwrap();
        }
        assert!(second_lifecycle
            .claim_pending_durable_with_inputs(|| now, || (now, "second".into()))
            .await
            .unwrap()
            .was_claimed());
        let assigned = load_agent_goal(&node, &session).await.unwrap().unwrap();
        assert_eq!(assigned.objective, "perform next assignment");
        assert_eq!(
            assigned.assignment_root_request_doc_id.as_deref(),
            Some(assigned_doc_id.as_str())
        );
        assert_eq!(assigned.token_budget, task_budget);
        assert_eq!(
            assigned.parsed_status(),
            Some(gents_protocol::goal_status::GoalStatus::Active)
        );
        assert_eq!(
            assigned.continuation_sequence(),
            original.continuation_sequence() + 1
        );
        assert_eq!(
            assigned.token_usage_baseline.unwrap_or_default(),
            if stopped { 100 } else { 0 }
        );
        assert_eq!(
            gents_observe::goal::refresh_goal_usage_from_access(&agent, &assigned)
                .await
                .unwrap(),
            if stopped { 0 } else { 100 }
        );
        assert!(
            !gents_observe::goal::update_goal_fields_if_status_from_access(
                &agent,
                &original,
                gents_protocol::goal_status::GoalStatus::Active,
                "objective: \"stale controller\""
            )
            .await
            .unwrap()
        );
    }

    // Concurrent serial claims follow durable arrival order.
    {
        let first = insert_pending_request_with_trigger(
            &node,
            &node_did,
            "z-serial-first",
            "first-serial-session",
            "2026-01-02T00:00:00Z",
            None,
            "interactive",
            Some("queued-serial-trigger"),
        )
        .await;
        let second = insert_pending_request_with_trigger(
            &node,
            &node_did,
            "a-serial-second",
            "second-serial-session",
            "2026-01-01T00:00:00Z",
            None,
            "interactive",
            Some("queued-serial-trigger"),
        )
        .await;
        seed_trigger_fires(
            &node,
            [&first, &second]
                .into_iter()
                .map(|request| {
                    serde_json::json!({
                        "fire_key": format!("test-fire:{}", request.request_id),
                        "owner_did": node_did,
                        "trigger_id": "queued-serial-trigger",
                        "source_collection": "Work",
                        "source_doc_id": request.request_id,
                        "request_id": request.request_id,
                        "session_id": request.session_id,
                        "queued_serial": true,
                        "goal_assignment_applied": false,
                    })
                })
                .collect(),
        )
        .await;
        let first_doc_id = first.doc_id.clone();
        let second_doc_id = second.doc_id.clone();
        let mut first_lifecycle = test_lifecycle(
            node.clone(),
            first,
            60,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        let mut second_lifecycle = test_lifecycle(
            node.clone(),
            second,
            60,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        let now = chrono::Utc::now();
        let (second_result, first_result) = nuclei::join!(
            second_lifecycle
                .claim_pending_durable_with_inputs(|| now, || (now, "second-generation".into())),
            first_lifecycle
                .claim_pending_durable_with_inputs(|| now, || (now, "first-generation".into())),
        );
        assert!(matches!(
            second_result.unwrap(),
            DurableClaimOutcome::NotClaimed(ClaimOutcome::Queued)
        ));
        assert!(first_result.unwrap().was_claimed());
        assert_eq!(
            durable_request_row(&node, &first_doc_id)
                .await
                .lifecycle_state,
            Some(RequestLifecycleState::Claimed)
        );
        assert_eq!(
            durable_request_row(&node, &second_doc_id)
                .await
                .lifecycle_state,
            Some(RequestLifecycleState::Pending)
        );
        assert!(matches!(
            second_lifecycle
                .claim_pending_durable_with_inputs(|| now, || (now, "second-generation".into()))
                .await
                .unwrap(),
            DurableClaimOutcome::NotClaimed(ClaimOutcome::Queued)
        ));
    }

    // Claim preserves same-session ordering and immutable request semantics.
    {
        let first = insert_pending_request(
            &node,
            "same-session-request-1",
            "same-session",
            "2026-01-01T00:00:00Z",
            None,
            "interactive",
        )
        .await;
        let first_doc_id = first.doc_id.clone();
        let refresh = format!(
            r#"mutation {{
                update_AgentRequest(
                    filter: {{ _docID: {{ _eq: "{first_doc_id}" }} }},
                    input: {{ content: "refreshed before claim" }}
                ) {{ _docID }}
            }}"#
        );
        assert!(
            node.execute(&refresh).await.has_errors(),
            "immutable request content changed"
        );
        let second = insert_pending_request(
            &node,
            "same-session-request-2",
            "same-session",
            "2026-01-01T00:00:01Z",
            None,
            "interactive",
        )
        .await;
        let mut first_lifecycle = test_lifecycle(
            node.clone(),
            first,
            60,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        let mut second_lifecycle = test_lifecycle(
            node.clone(),
            second,
            60,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        assert_eq!(
            first_lifecycle.claim_with_identity().await.unwrap(),
            ClaimOutcome::Claimed
        );
        assert_eq!(
            first_lifecycle.request().content,
            "same-session request",
            "claim must preserve immutable request semantics"
        );
        let claimed_cid = first_lifecycle
            .request_commit_cid()
            .expect("successful claim records its exact DefraDB commit")
            .to_string();
        let commits = gents_store::graphql::composite_commits(
            node.as_ref(),
            &first_doc_id,
            "verify_exact_claim_version",
        )
        .await
        .unwrap();
        assert_eq!(
            commits.first().map(|commit| commit.cid.as_str()),
            Some(claimed_cid.as_str()),
            "the recorded claim CID must remain the latest durable request version"
        );
        assert!(
            commits.iter().any(|commit| commit.cid == claimed_cid),
            "the recorded claim CID must be a real composite commit"
        );
        assert_eq!(
            second_lifecycle.claim_with_identity().await.unwrap(),
            ClaimOutcome::Queued
        );
    }

    // Background claim snapshots transcript before successor input.
    {
        let session_id = "background-claim-snapshot";
        let (request, source_doc) =
            signed_background_claim_fixture(&node, session_id, "snapshot").await;
        for (sequence, text, suffix) in [
            (
                1,
                "first notification",
                "background-completion-notification:child-1:agent",
            ),
            (2, "prior context", "prior-context"),
        ] {
            gents_session::session::import_history_observation_as(
                &agent,
                gents_session::session::HistoryObservation {
                    request_id: &source_doc,
                    session_id,
                    node_did: &node_did,
                    requester_did: Some(&agent_did),
                    text,
                    message_key_suffix: suffix,
                    sequence,
                    tool_call: None,
                },
            )
            .await;
        }
        let request_doc_id = request.doc_id.clone();
        let mut lifecycle = test_lifecycle(
            node.clone(),
            request,
            60,
            ExecutionOrigin::Scheduled,
            TEST_BACKEND_ID,
        );
        assert_eq!(
            lifecycle.claim_with_identity().await.unwrap(),
            ClaimOutcome::Claimed
        );
        assert_eq!(
            lifecycle.background_completion_input_through_sequence(),
            Some(2)
        );
        let snapshot = agent
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{
                    background_completion_input_through_sequence
                    background_completion_notification_keys_json
                }} }}"#,
                escape_graphql_string(&request_doc_id)
            ))
            .await
            .unwrap();
        let row = &snapshot["data"]["AgentRequest"][0];
        assert_eq!(
            row["background_completion_input_through_sequence"].as_i64(),
            Some(2)
        );
        assert_eq!(
            serde_json::from_str::<Vec<String>>(
                row["background_completion_notification_keys_json"]
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
            vec!["background-completion-notification:child-1:agent"]
        );
        gents_session::session::import_history_observation_as(
            &agent,
            gents_session::session::HistoryObservation {
                request_id: &source_doc,
                session_id,
                node_did: &node_did,
                requester_did: Some(&agent_did),
                text: "successor notification",
                message_key_suffix: "background-completion-notification:child-2:agent",
                sequence: 3,
                tool_call: None,
            },
        )
        .await;
        let history = gents_session::session::load_sequenced_history_projection_on(
            &agent,
            session_id,
            &node_did,
            Some(&agent_did),
            lifecycle.background_completion_input_through_sequence(),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            history.len(),
            2,
            "successor input must stay out of this attempt"
        );
    }

    // Claim pins configured budget and reclaim preserves unlimited or zero.
    for (index, configured, durable_override) in [
        (0, Some(50_u64), None),
        (1, None, None),
        (2, Some(1_u64), Some(0_i64)),
    ] {
        let mut request = insert_pending_request(
            &node,
            &format!("budget-{index}"),
            &format!("budget-session-{index}"),
            "2026-01-01T00:00:00Z",
            None,
            "interactive",
        )
        .await;
        request.max_total_tokens = Some(999);
        let mut first = test_lifecycle(
            node.clone(),
            request,
            3600,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        first.set_configured_max_total_tokens(configured);
        assert!(matches!(
            first.claim_with_identity().await.unwrap(),
            ClaimOutcome::Claimed
        ));
        assert_eq!(
            first.request().max_total_tokens,
            configured.map(|value| value as i64)
        );
        let mut resumed_request = first.request().clone();
        let expected = durable_override.or(resumed_request.max_total_tokens);
        let budget_patch = durable_override
            .map(|limit| format!(", max_total_tokens: {limit}"))
            .unwrap_or_default();
        let mutation = format!(
            r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "pending"{budget_patch} }}) {{ _docID }} }}"#,
            escape_graphql_string(&resumed_request.doc_id)
        );
        agent
            .transact_write("test.requeue_budget", |txn| {
                let mutation = &mutation;
                Box::pin(async move {
                    txn.execute_local_response(mutation).await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        resumed_request.max_total_tokens = expected;
        let mut resumed = test_lifecycle(
            node.clone(),
            resumed_request,
            3600,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        resumed.set_configured_max_total_tokens(Some(10_000));
        assert!(matches!(
            resumed.claim_with_identity().await.unwrap(),
            ClaimOutcome::Claimed
        ));
        assert_eq!(resumed.request().max_total_tokens, expected);
    }

    // Claim pins the resolved turn budget and reclaim keeps it, so a later claim
    // cannot widen a budget the run already ran under.
    for (index, configured) in [(0_u64, Some(5_u64)), (1, None)] {
        let mut request = insert_pending_request(
            &node,
            &format!("turns-{index}"),
            &format!("turns-session-{index}"),
            "2026-01-01T00:00:00Z",
            None,
            "interactive",
        )
        .await;
        // A caller may narrow the budget in its input; the claim writes only the
        // value the owner resolved, never the raw request.
        request.input.max_turns = Some(2);
        let mut first = test_lifecycle(
            node.clone(),
            request,
            3600,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        first.set_configured_max_turns(configured);
        assert!(matches!(
            first.claim_with_identity().await.unwrap(),
            ClaimOutcome::Claimed
        ));
        assert_eq!(
            first.request().max_turns,
            configured.map(|turns| turns as i64)
        );
        let resumed_request = first.request().clone();
        let mutation = format!(
            r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "pending" }}) {{ _docID }} }}"#,
            escape_graphql_string(&resumed_request.doc_id)
        );
        agent
            .transact_write("test.requeue_turns", |txn| {
                let mutation = &mutation;
                Box::pin(async move {
                    txn.execute_local_response(mutation).await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        let pinned = resumed_request.max_turns;
        let mut resumed = test_lifecycle(
            node.clone(),
            resumed_request,
            3600,
            ExecutionOrigin::Interactive,
            TEST_BACKEND_ID,
        );
        resumed.set_configured_max_turns(Some(1_000));
        assert!(matches!(
            resumed.claim_with_identity().await.unwrap(),
            ClaimOutcome::Claimed
        ));
        assert_eq!(
            resumed.request().max_turns,
            pinned,
            "a reclaim keeps the budget the first claim pinned"
        );
    }
}
