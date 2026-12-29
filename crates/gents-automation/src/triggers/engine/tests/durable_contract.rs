use super::*;
use gents_observe::triggers::engine::durable;
use gents_protocol::trigger_delivery::{FireIdentity, TriggerFire};
use gents_store::test_support::{
    fixture_agent, fixture_agent_access, fixture_root, FIXTURE_AGENT_NONCE,
};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
struct Fire {
    identity: FireIdentity,
    session: String,
    serial: bool,
    emit_outcome: bool,
    goal_backed: bool,
}

#[derive(Clone, Deserialize)]
struct Request {
    fire: Fire,
    running: bool,
    terminal: bool,
    assignment_replaced: bool,
    goal_assignment_applied: bool,
}

#[derive(Clone, Deserialize)]
struct GoalBinding {
    owner: String,
    session: String,
    assignment: FireIdentity,
    status: String,
}
impl GoalBinding {
    fn observation(&self) -> durable::GoalOutcomeBinding {
        durable::GoalOutcomeBinding {
            owner_did: self.owner.clone(),
            session_id: self.session.clone(),
            assignment_request_id: self.assignment.request_id(),
            status: self.status.clone(),
        }
    }
}

#[derive(Deserialize)]
struct State {
    requests: Vec<Request>,
    outcomes: Vec<FireIdentity>,
    goals: Vec<GoalBinding>,
}

fn decode<T>(value: &serde_json::Value) -> T
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value(value.clone()).unwrap()
}

fn receipt(fire: &Fire, index: usize) -> TriggerFire {
    let key = durable::fire_key(&fire.identity);
    TriggerFire {
        fire_key: key.clone(),
        identity: fire.identity.clone(),
        task_id: "contract-task".into(),
        request_id: fire.identity.request_id(),
        session_id: fire.session.clone(),
        goal_id: fire.goal_backed.then(|| {
            gents_protocol::goal::deterministic_goal_id(&fire.identity.owner_did, &fire.session)
        }),
        goal_objective: fire.goal_backed.then(|| "contract objective".into()),
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        goal_assignment_applied: false,
        emit_outcome: fire.emit_outcome,
        queued_serial: fire.serial,
        source_handoff_id: Some(format!("source:{}", fire.identity.source_doc_id)),
        reply_session_id: Some("reply-session".into()),
        shard_id: None,
        attempt: None,
        created_at: format!("2030-01-01T00:00:{index:02}Z"),
    }
}

async fn build_fire_request(
    fire: &TriggerFire,
    agent: &dyn gents_store::identity::NodeIdentity,
) -> anyhow::Result<gents_protocol::request_admission::AgentRequestCreate> {
    let spec = gents_session::request::lifecycle::materialize::pending_agent_request_spec(
        gents_session::request::lifecycle::materialize::PendingAgentRequest {
            node_did: &fire.identity.owner_did,
            agent_did: agent.did(),
            content: "contract task",
            execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Interactive,
            trigger_lineage: gents_session::request::lifecycle::TriggerLineage {
                trigger_id: Some(fire.identity.logical_trigger_id().to_owned()),
                trigger_kind: Some("schedule".into()),
                source_doc_id: None,
                correlation: None,
                trigger_context: None,
            },
            conversation_title: None,
            workspace_lineage: None,
            requester_did: None,
            trigger_doc_id: Some("trigger-doc-contract"),
        },
        &fire.request_id,
        &fire.session_id,
        Some(&fire.fire_key),
    )?;
    gents_session::request::lifecycle::materialize::build_signed_request(
        spec,
        gents_session::request::lifecycle::materialize::RequestSigner::Identity(agent),
    )
    .await
}

/// Admits a fire through production `durable::stage_task_delivery_in_txn`,
/// optionally advancing the admitted request / receipt to a post-admission
/// fixture state when seeding crash-boundary preconditions.
async fn admit_fire_through_production(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    fire: &TriggerFire,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    post_lifecycle_state: Option<&str>,
) -> anyhow::Result<durable::TaskDeliveryAdmission> {
    let mut admit_fire = fire.clone();
    admit_fire.goal_assignment_applied = false;
    let admitted =
        durable::stage_task_delivery_in_txn(txn, &admit_fire, true, true, create).await?;
    if !admitted.duplicate {
        if let Some(state) = post_lifecycle_state.filter(|state| *state != "pending") {
            txn.execute(&format!(
                "mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: \"{}\" }} }}, input: {{ lifecycle_state: \"{}\" }}) {{ _docID }} }}",
                escape_graphql_string(&admitted.request.doc_id),
                escape_graphql_string(state),
            ))
            .await?;
        }
        if fire.goal_assignment_applied {
            txn.execute(&format!(
                "mutation {{ update_TriggerFire(filter: {{ fire_key: {{ _eq: \"{}\" }} }}, input: {{ goal_assignment_applied: true }}) {{ _docID }} }}",
                escape_graphql_string(&fire.fire_key),
            ))
            .await?;
        }
    }
    Ok(admitted)
}

#[test]
fn durable_delivery_predicates_match_executable_lean_owners() {
    gents_lean_vocab::families::trigger_delivery_fire_identity::replay(|input| {
        let id: FireIdentity = gents_lean_vocab::family::recode(&input.identity);
        gents_lean_vocab::families::trigger_delivery_fire_identity::FireIdentityKeys {
            key: durable::fire_key(&id),
            request_id: id.request_id(),
            session_id: id.session_id(),
            outcome_id: id.outcome_id(),
        }
    });
    gents_lean_vocab::families::trigger_delivery_session_resolution::replay(|i| {
        durable::resolve_session_id(
            &FireIdentity {
                owner_did: i.identity.owner_did.clone(),
                trigger_id: i.identity.trigger_id.clone(),
                source_collection: i.identity.source_collection.clone(),
                source_doc_id: i.identity.source_doc_id.clone(),
            },
            i.target.as_deref(),
            i.owned,
            i.create_missing,
        )
    });
    gents_lean_vocab::families::trigger_delivery_outcome_reasons::replay(|input| {
        let state: State = gents_lean_vocab::family::recode(&input.pre);
        let request = &state.requests[0];
        let mut fire = receipt(&request.fire, 0);
        fire.goal_assignment_applied = request.goal_assignment_applied;
        let binding = state.goals.first().map(GoalBinding::observation);
        let reason = durable::fire_outcome_reason(
            &fire,
            request.terminal,
            request.assignment_replaced,
            binding.as_ref(),
        );
        gents_lean_vocab::families::trigger_delivery_outcome_reasons::OutcomeReasonOutput {
            due: reason.is_some(),
            reason,
        }
    });
    gents_lean_vocab::families::trigger_delivery_retained_outcome_classification::replay(|input| {
        let request: Request = gents_lean_vocab::family::recode(&input.request);
        let mut fire = receipt(&request.fire, 0);
        fire.goal_assignment_applied = request.goal_assignment_applied;
        let retained: Option<GoalBinding> = input
            .retained
            .as_ref()
            .map(gents_lean_vocab::family::recode);
        let current: Option<GoalBinding> =
            input.current.as_ref().map(gents_lean_vocab::family::recode);
        let retained = retained.as_ref().map(GoalBinding::observation);
        let current = current.as_ref().map(GoalBinding::observation);
        let binding =
            durable::select_goal_outcome_binding(&fire, retained.as_ref(), current.as_ref());
        gents_lean_vocab::families::trigger_delivery_retained_outcome_classification::RetainedClassification {
                classification: durable::fire_outcome_reason(
                    &fire,
                    request.terminal,
                    durable::assignment_replaced(&fire, binding.as_ref()),
                    binding.as_ref(),
                ),
            }
    });
    gents_lean_vocab::families::trigger_delivery_queue_claims::replay(|input| {
        let identity: FireIdentity = gents_lean_vocab::family::recode(&input.identity);
        let rows: Vec<gents_session::request::lifecycle::arrival_order::ClaimObservation> =
            gents_lean_vocab::family::recode(&input.observations);
        let candidate = rows
            .iter()
            .find(|row| row.document == identity.fire_key())
            .unwrap();
        gents_lean_vocab::families::trigger_delivery_queue_claims::QueueClaimOutput {
            can_claim: gents_session::request::lifecycle::arrival_order::observed_claim_allowed(
                candidate, &rows,
            ),
        }
    });
}

#[nuclei::test]
async fn generated_latest_delivery_admission_preserves_rejected_and_replayed_work() {
    for (case_index, case) in gents_lean_vocab::families::trigger_delivery_latest_admission::cases()
        .iter()
        .enumerate()
    {
        let pending_state =
            gents_protocol::request_lifecycle::RequestLifecycleState::parse(&case.input.seeded)
                .unwrap();
        let (db, _user, _client, behavior) = signed_materializer_agent(&format!(
            "latest-delivery-{case_index}-{}",
            pending_state.as_str()
        ))
        .await;
        let node = db.node.clone();
        let access = agent_access(&node, &behavior);
        let owner = behavior.node_did().to_owned();
        let agent_did = behavior.agent_did.clone();
        let pre: State = gents_lean_vocab::family::recode(&case.input.pre);
        let next: Fire = gents_lean_vocab::family::recode(&case.input.fire);
        let allowed = case.input.destination_allowed;
        let mut task = resolved_task("replace work");
        task.agent_did = agent_did.clone();
        if allowed {
            access
                .transact_write("test.latest_delivery_session", |txn| {
                    let (session, owner) = (&next.session, &owner);
                    Box::pin(async move {
                        gents_session::test_support::stage_agent_owned_session_in_txn(
                            txn,
                            owner,
                            session,
                            Some(owner.as_str()),
                            &chrono::Utc::now().to_rfc3339(),
                        )
                        .await
                    })
                })
                .await
                .unwrap();
        }
        for (index, request) in pre.requests.iter().enumerate() {
            let mut fire = receipt(&request.fire, index);
            fire.identity.owner_did = owner.clone();
            fire.fire_key = fire.identity.fire_key();
            fire.request_id = fire.identity.request_id();
            fire.task_id = task.task_id.clone();
            access.transact_write(
            "test.seed_latest_delivery", |txn| {
                let fire = &fire;
                let owner = &owner;
                let agent_did = &agent_did;
                Box::pin(async move {
                    let request = gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!({
                            "request_id": fire.request_id, "node_did": owner,
                            "requester_did": owner, "session_id": fire.session_id,
                            "agent_did": agent_did, "purpose": "normal", "content": "prior work",
                            "lifecycle_state": pending_state.as_str(), "caused_by_trigger_id": fire.identity.trigger_id,
                            "caused_by_trigger_kind": "schedule", "created_at": fire.created_at
                        })).await;
                    durable::stage_fire_receipt(txn, fire).await?;
                    txn.execute_with_variables(
                        "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                        &serde_json::json!({"input": request}),
                    ).await?;
                    Ok::<_, anyhow::Error>(())
                })
            },
        ).await.unwrap();
        }
        let mut schedule = resolved_schedule(&next.identity.trigger_id, task.clone());
        schedule.session_id_template = Some(next.session.clone());
        schedule.concurrency = ConcurrencyMode::LatestOnly;
        let snapshot = snapshot_with_agent_and_schedules(
            behavior,
            RapidHashMap::from_iter([(next.identity.trigger_id.clone(), schedule)]),
        );
        let (_tx, rx) = watch::channel(snapshot);
        let materializer = Arc::new(ProductionMaterializer::new(node.clone(), rx.clone()));
        let engine = TriggerEngine::new(rx, materializer);
        let result = engine
            .dispatch(FireIntent {
                trigger_id: Some(next.identity.trigger_id.clone()),
                trigger_kind: TriggerKind::Schedule,
                task,
                concurrency: ConcurrencyMode::LatestOnly,
                event_vars: serde_json::json!({}),
                doc_vars: None,
                correlation: None,
                group_vars: None,
                trigger_context: None,
                args_vars: None,
                durable_fire_key: next.identity.source_doc_id.clone(),
                pre_materialized_request_id: None,
                event_source_generation: None,
                manual_command_run: None,
                on_result: Box::new(|_| {}),
            })
            .await;
        let outcome = match result {
            FireResult::Fired { .. } => "fired",
            FireResult::Duplicate { .. } => "duplicate",
            _ => "rejected",
        };
        let response = access
            .execute("{ TriggerFire { fire_key } AgentRequest { request_id lifecycle_state } }")
            .await
            .unwrap();
        let data = &response["data"];
        let rows = data["AgentRequest"].as_array().unwrap();
        let mut admitted: Vec<FireIdentity> = pre
            .requests
            .iter()
            .map(|request| request.fire.identity.clone())
            .collect();
        if !admitted.contains(&next.identity) {
            admitted.push(next.identity.clone());
        }
        let requests = admitted
            .iter()
            .filter_map(|identity| {
                let mut id = identity.clone();
                id.owner_did = owner.clone();
                rows.iter()
                    .find(|row| row["request_id"] == id.request_id())
                    .map(|row| {
                        gents_lean_vocab::families::trigger_delivery_latest_admission::LatestRowWire {
                            identity: gents_lean_vocab::family::recode(identity),
                            lifecycle: row["lifecycle_state"].as_str().unwrap().to_owned(),
                        }
                    })
            })
            .collect();
        case.check(
            gents_lean_vocab::families::trigger_delivery_latest_admission::LatestAdmissionOutput {
                outcome: outcome.to_owned(),
                receipt_count: data["TriggerFire"].as_array().unwrap().len() as u64,
                request_count: rows.len() as u64,
                requests,
            },
        );
    }
}

#[nuclei::test]
async fn generated_fire_transactions_are_atomic_and_owner_scoped() {
    for case in gents_lean_vocab::families::trigger_delivery_fire_admission::cases() {
        let node_db = gents_store::test_support::TestStore::start_as(
            "generated-fire-transactions-are-atomic-a",
            gents_store::identity::NodeIdentity::did(&fixture_root()),
            gents_observe::lifecycle_hooks::composition(),
        )
        .await;
        let node = node_db.node.clone();
        let pre: State = gents_lean_vocab::family::recode(&case.input.pre);
        let f: Fire = gents_lean_vocab::family::recode(&case.input.fire);
        let owners: std::collections::BTreeSet<String> = pre
            .requests
            .iter()
            .map(|request| request.fire.identity.owner_did.clone())
            .chain(std::iter::once(f.identity.owner_did.clone()))
            .collect();
        let mut owner_agents = rapidhash::RapidHashMap::default();
        for (idx, owner) in owners.iter().enumerate() {
            let nonce = format!("{:064x}", idx + 1);
            crate::triggers::callback::seed_test_agent_with_nonce(&node, owner, &nonce).await;
            let agent = fixture_agent(&nonce);
            let access = fixture_agent_access(&node, &nonce);
            owner_agents.insert(owner.clone(), (agent, access));
        }
        for (index, request) in pre.requests.iter().enumerate() {
            let fire = receipt(&request.fire, index);
            let lifecycle = if request.terminal {
                "completed"
            } else if request.running {
                "claimed"
            } else {
                "pending"
            };
            let (agent, access) = &owner_agents[&fire.identity.owner_did];
            let create = build_fire_request(&fire, agent.as_ref()).await.unwrap();
            access
                .transact_write("test.seed_fire", |txn| {
                    let (fire, create) = (&fire, &create);
                    Box::pin(async move {
                        admit_fire_through_production(txn, fire, create, Some(lifecycle)).await
                    })
                })
                .await
                .unwrap();
        }
        let fire = receipt(&f, pre.requests.len());
        let commit = case.input.commit;
        let (agent, access) = &owner_agents[&fire.identity.owner_did];
        let create = build_fire_request(&fire, agent.as_ref()).await.unwrap();
        let result = access
            .transact_write("test.fire_crash_boundary", |txn| {
                let (fire, create) = (&fire, &create);
                Box::pin(async move {
                    durable::stage_task_delivery_in_txn(txn, fire, true, true, create).await?;
                    anyhow::ensure!(commit, "injected pre-commit crash");
                    Ok(())
                })
            })
            .await;
        let observer = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(node.node_identity_did().unwrap()).unwrap(),
        );
        let post = observed_delivery_state(&observer, FireIdentity::clone).await;
        case.check(
            gents_lean_vocab::families::trigger_delivery_fire_admission::AdmissionOutput {
                source_allowed: gents_documents::event_trigger::outcome_source_allowed(
                    &fire.identity.source_collection,
                    fire.emit_outcome,
                ),
                committed: result.is_ok(),
                post: gents_lean_vocab::family::recode(&post),
            },
        );
    }
}

/// The trigger-delivery state production holds: receipts in admission order,
/// the admitted request of each receipt, published outcomes in receipt order and
/// Goal bindings whose assignment is an admitted fire. `modeled` maps a stored
/// identity back to the modeled one.
async fn observed_delivery_state<F>(
    access: &gents_store::config_client::ConfigAccess,
    modeled: F,
) -> serde_json::Value
where
    F: Fn(&FireIdentity) -> FireIdentity,
{
    let response = access
        .execute(&format!(
            "{{ TriggerFire {{ {} }} AgentRequest {{ _docID request_id lifecycle_state }} FireOutcome {{ handoff_id }} Goal {{ node_did session_id assignment_root_request_doc_id status }} }}",
            durable::FIRE_FIELDS
        ))
        .await
        .unwrap();
    let data = &response["data"];
    let mut fires: Vec<TriggerFire> = decode(&data["TriggerFire"]);
    fires.sort_by(|left, right| left.created_at.cmp(&right.created_at));
    let requests: Vec<gents_protocol::row::AgentRequestRow> = decode(&data["AgentRequest"]);
    let published: Vec<String> = data["FireOutcome"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["handoff_id"].as_str().unwrap().to_owned())
        .collect();
    let bindings: Vec<durable::GoalOutcomeBinding> = data["Goal"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|goal| {
            let root = goal["assignment_root_request_doc_id"].as_str()?;
            let assignment = requests
                .iter()
                .find(|row| row.doc_id.as_deref() == Some(root))?;
            Some(durable::GoalOutcomeBinding {
                owner_did: goal["node_did"].as_str().unwrap().to_owned(),
                session_id: goal["session_id"].as_str().unwrap().to_owned(),
                assignment_request_id: assignment.request_id.clone(),
                status: goal["status"].as_str().unwrap().to_owned(),
            })
        })
        .collect();
    let identity = |fire: &TriggerFire| serde_json::to_value(modeled(&fire.identity)).unwrap();
    let binding = |fire: &TriggerFire| {
        bindings
            .iter()
            .find(|goal| {
                goal.owner_did == fire.identity.owner_did && goal.session_id == fire.session_id
            })
            .cloned()
    };
    serde_json::json!({
        "receipts": fires.iter().map(identity).collect::<Vec<_>>(),
        "requests": fires.iter().filter_map(|fire| {
            let state = requests.iter().find(|row| row.request_id == fire.request_id)?.lifecycle_state;
            Some(serde_json::json!({
                "fire": {
                    "identity": identity(fire), "session": fire.session_id,
                    "serial": fire.queued_serial, "emit_outcome": fire.emit_outcome,
                    "goal_backed": fire.goal_id.is_some(),
                },
                "running": state.is_some_and(|state| matches!(
                    state,
                    gents_protocol::request_lifecycle::RequestLifecycleState::Claimed
                        | gents_protocol::request_lifecycle::RequestLifecycleState::Processing
                )),
                "terminal": state.is_some_and(|state| state.is_terminal()),
                "assignment_replaced": durable::assignment_replaced(fire, binding(fire).as_ref()),
                "goal_assignment_applied": fire.goal_assignment_applied,
            }))
        }).collect::<Vec<_>>(),
        "outcomes": fires.iter()
            .filter(|fire| published.contains(&fire.identity.outcome_id()))
            .map(identity)
            .collect::<Vec<_>>(),
        "goals": bindings.iter().filter_map(|goal| {
            let fire = fires.iter().find(|fire| fire.request_id == goal.assignment_request_id)?;
            let assignment = modeled(&fire.identity);
            Some(serde_json::json!({
                "owner": if goal.owner_did == fire.identity.owner_did {
                    assignment.owner_did.clone()
                } else {
                    goal.owner_did.clone()
                },
                "session": goal.session_id, "assignment": assignment, "status": goal.status,
            }))
        }).collect::<Vec<_>>(),
    })
}

#[nuclei::test]
async fn restart_outcome_recovery_matches_modeled_crash_boundaries() {
    for case in gents_lean_vocab::families::trigger_delivery_outcome_recovery::cases() {
        let pre: State = gents_lean_vocab::family::recode(&case.input.pre);
        let request = &pre.requests[0];
        let identity = request.fire.identity.clone();
        let session = request.fire.session.clone();
        let fire = TriggerFire {
            fire_key: identity.fire_key(),
            identity: identity.clone(),
            task_id: "recovery-task".into(),
            request_id: identity.request_id(),
            session_id: session.clone(),
            goal_id: request.fire.goal_backed.then(|| {
                gents_protocol::goal::deterministic_goal_id(&identity.owner_did, &session)
            }),
            goal_objective: request.fire.goal_backed.then(|| "finish assignment".into()),
            goal_token_budget: None,
            goal_max_infrastructure_retries: None,
            goal_assignment_applied: request.goal_assignment_applied,
            emit_outcome: request.fire.emit_outcome,
            queued_serial: request.fire.serial,
            source_handoff_id: Some("source-assignment".into()),
            reply_session_id: None,
            shard_id: None,
            attempt: None,
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        let directory = tempfile::tempdir().unwrap();
        let (root, key) = (
            gents_store::identity::NodeIdentity::did(&fixture_root()).to_owned(),
            directory.path().join("node.key"),
        );
        nuclei::task::spawn_blocking(move || {
            gents_store::test_support::write_held_identity_key(&root, &key)
        })
        .await;
        let mut db = gents_store::test_support::TestStore::open_at(
            directory.path(),
            None,
            gents_observe::lifecycle_hooks::composition(),
        )
        .await
        .unwrap();
        let node = db.node.clone();
        crate::triggers::callback::seed_test_agent(&node, &fire.identity.owner_did).await;
        let agent = fixture_agent(FIXTURE_AGENT_NONCE);
        let terminal = request.terminal;
        let state = if terminal { "completed" } else { "pending" };
        let goal_status = pre.goals.first().map(|goal| goal.status.clone());
        let replaced = request.assignment_replaced;
        let published = !pre.outcomes.is_empty();
        let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
        let create = build_fire_request(&fire, agent.as_ref()).await.unwrap();
        let session_doc = access
            .transact_write("test.seed_terminal_outcome_boundary", |txn| {
                let (fire, create, goal_status) = (&fire, &create, &goal_status);
                Box::pin(async move {
                    let admitted =
                        admit_fire_through_production(txn, fire, create, Some(state)).await?;
                    let session_doc = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn,
                        &fire.identity.owner_did,
                        &fire.session_id,
                    )
                    .await?
                    .expect("admitted session")
                    .doc_id;
                    if goal_status.is_some() || replaced {
                        txn.execute_with_variables(
                            "mutation($input: GoalMutationInputArg!) {create_Goal(input: $input) {_docID}}",
                            &serde_json::json!({"input": {
                                "goal_id": fire.goal_id, "node_did": fire.identity.owner_did,
                                "session_id": fire.session_id, "objective": "finish assignment",
                                "_filed_underID": session_doc, "session_doc_id": session_doc,
                                "status": goal_status.as_deref().unwrap_or("active"),
                                "assignment_root_request_doc_id": admitted.request.doc_id,
                            }}),
                        )
                        .await?;
                    }
                    if published {
                        durable::stage_outcome(
                            txn,
                            fire,
                            durable::OutcomeStage {
                                goal: None,
                                assignment_replaced: false,
                                request_terminal: terminal,
                                terminal_state: state,
                                reason: state,
                            },
                            "2026-01-01T00:00:01Z",
                        )
                        .await?;
                    }
                    Ok::<_, anyhow::Error>(session_doc)
                })
            })
            .await
            .unwrap();
        if replaced {
            let replacement_spec =
                gents_session::request::lifecycle::materialize::pending_agent_request_spec(
                    gents_session::request::lifecycle::materialize::PendingAgentRequest {
                        node_did: &fire.identity.owner_did,
                        agent_did: agent.did(),
                        content: "contract task replacement",
                        execution_origin:
                            gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                        trigger_lineage: gents_session::request::lifecycle::TriggerLineage {
                            trigger_id: None,
                            trigger_kind: None,
                            source_doc_id: None,
                            correlation: None,
                            trigger_context: None,
                        },
                        conversation_title: None,
                        workspace_lineage: None,
                        requester_did: None,
                        trigger_doc_id: None,
                    },
                    "recovery-replacement",
                    &fire.session_id,
                    None,
                )
                .unwrap();
            let replacement_create =
                gents_session::request::lifecycle::materialize::build_signed_request(
                    replacement_spec,
                    gents_session::request::lifecycle::materialize::RequestSigner::Identity(
                        agent.as_ref(),
                    ),
                )
                .await
                .unwrap();
            let _ = &session_doc;
            access
                .transact_write("test.seed_replaced_assignment", |txn| {
                    let (fire, replacement_create) = (&fire, &replacement_create);
                    Box::pin(async move {
                        let replacement =
                            gents_session::request::lifecycle::runtime_publication::publish(
                                txn,
                                replacement_create,
                            )
                            .await?;
                        if state != "pending" {
                            txn.execute(&format!(
                                "mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: \"{}\" }} }}, input: {{ lifecycle_state: \"{}\" }}) {{ _docID }} }}",
                                escape_graphql_string(&replacement),
                                escape_graphql_string(state),
                            ))
                            .await?;
                        }
                        txn.execute(&format!(
                            "mutation {{update_Goal(filter: {{session_id: {{_eq: \"{}\"}}}}, input: {{assignment_root_request_doc_id: \"{}\"}}) {{_docID}}}}",
                            escape_graphql_string(&fire.session_id),
                            escape_graphql_string(&replacement),
                        ))
                        .await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
                .unwrap();
        }
        drop(access);
        drop(node);
        db.simulate_process_crash().await.unwrap();
        let node = db.node.clone();
        let recovered = durable::recover_outcomes(&node, &fire.identity.owner_did, agent.as_ref())
            .await
            .unwrap();
        let recovered_again =
            durable::recover_outcomes(&node, &fire.identity.owner_did, agent.as_ref())
                .await
                .unwrap();
        let post = observed_delivery_state(
            &fixture_agent_access(&node, FIXTURE_AGENT_NONCE),
            FireIdentity::clone,
        )
        .await;
        case.check(
            gents_lean_vocab::families::trigger_delivery_outcome_recovery::OutcomeRecoveryOutput {
                post: gents_lean_vocab::family::recode(&post),
                recovered: recovered as u64,
                recovered_again: recovered_again as u64,
            },
        );
        node.shutdown().await.expect("node shutdown");
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OutcomeAction {
    Admit {
        fire: Fire,
    },
    Claim {
        identity: FireIdentity,
    },
    RequestTerminal {
        identity: FireIdentity,
        terminal_state: String,
        commit: bool,
    },
    GoalStatus {
        identity: FireIdentity,
        status: String,
    },
    Recover {
        commit: bool,
    },
}

async fn persisted_outcome_requests(
    access: &gents_store::config_client::ConfigAccess,
) -> Vec<gents_protocol::row::AgentRequestRow> {
    let response = access
        .execute(&format!(
            "{{AgentRequest {{{} lifecycle_state}}}}",
            gents_protocol::row::AGENT_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    serde_json::from_value(response["data"]["AgentRequest"].clone()).unwrap()
}

#[nuclei::test]
async fn generated_terminal_outcome_action_traces_use_native_owners() {
    for case in gents_lean_vocab::families::trigger_delivery_outcome_trace::cases() {
        let name = &case.input.name;
        let directory = tempfile::tempdir().unwrap();
        let (root, key) = (
            gents_store::identity::NodeIdentity::did(&fixture_root()).to_owned(),
            directory.path().join("node.key"),
        );
        nuclei::task::spawn_blocking(move || {
            gents_store::test_support::write_held_identity_key(&root, &key)
        })
        .await;
        let db = gents_store::test_support::TestStore::open_at(
            directory.path(),
            None,
            gents_observe::lifecycle_hooks::composition(),
        )
        .await
        .unwrap();
        let node = db.node.clone();
        let agent = fixture_agent(FIXTURE_AGENT_NONCE);
        let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
        let owners: std::collections::BTreeSet<String> = case
            .input
            .actions
            .iter()
            .filter_map(|wire| {
                let action: OutcomeAction = gents_lean_vocab::family::recode(wire);
                match action {
                    OutcomeAction::Admit { fire } => Some(fire.identity.owner_did),
                    _ => None,
                }
            })
            .collect();
        for owner in &owners {
            crate::triggers::callback::seed_test_agent(&node, owner).await;
        }
        let mut terminal_states = std::collections::BTreeMap::new();
        let mut steps = Vec::new();
        let mut pre = observed_delivery_state(&access, FireIdentity::clone).await;
        for (index, wire) in case.input.actions.iter().enumerate() {
            let action: OutcomeAction = gents_lean_vocab::family::recode(wire);
            match action {
                OutcomeAction::Admit { fire } => {
                    let receipt = receipt(&fire, index);
                    let create = build_fire_request(&receipt, agent.as_ref()).await.unwrap();
                    access
                        .transact_write("test.outcome_trace_admit", |txn| {
                            let (receipt, create) = (&receipt, &create);
                            Box::pin(async move {
                                durable::stage_task_delivery_in_txn(
                                    txn, receipt, true, true, create,
                                )
                                .await
                            })
                        })
                        .await
                        .ok();
                }
                OutcomeAction::Claim { identity } => {
                    let rows = persisted_outcome_requests(&access).await;
                    let row = rows
                        .iter()
                        .find(|row| row.request_id == identity.request_id())
                        .unwrap();
                    let request = gents_protocol::row::AgentRequest::try_from(row.clone()).unwrap();
                    let mut lifecycle = gents_session::request::lifecycle::RequestLifecycle::new_with_execution_binding(
                        node.clone(),
                        request,
                        60,
                        gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                        "test-backend",
                    );
                    lifecycle.bind_managed_agent(agent.as_ref()).unwrap();
                    let now = chrono::Utc::now();
                    assert!(
                        lifecycle
                            .claim_pending_durable_with_inputs(
                                || now,
                                || (now, uuid::Uuid::new_v4().to_string())
                            )
                            .await
                            .unwrap()
                            .was_claimed(),
                        "{name}"
                    );
                }
                OutcomeAction::RequestTerminal {
                    identity,
                    terminal_state,
                    commit,
                } => {
                    if commit {
                        terminal_states.insert(identity.request_id(), terminal_state.clone());
                    }
                    let result = access.transact_write("test.inject_terminal_publication_gap", |txn| {
                        let identity = &identity;
                        let terminal_state = &terminal_state;
                        Box::pin(async move {
                            txn.execute(&format!("mutation {{update_AgentRequest(filter: {{request_id: {{_eq: \"{}\"}}}}, input: {{lifecycle_state: \"{}\"}}) {{_docID}}}}", escape_graphql_string(&identity.request_id()), escape_graphql_string(terminal_state))).await?;
                            anyhow::ensure!(commit, "injected terminal transaction crash"); Ok(())
                        })
                    }).await;
                    assert_eq!(result.is_ok(), commit, "{name}");
                }
                OutcomeAction::GoalStatus { identity, status } => {
                    let rows = persisted_outcome_requests(&access).await;
                    let request = rows
                        .iter()
                        .find(|row| row.request_id == identity.request_id())
                        .unwrap();
                    access.write("test.inject_goal_publication_gap", &format!("mutation {{update_Goal(filter: {{node_did: {{_eq: \"{}\"}}, session_id: {{_eq: \"{}\"}}}}, input: {{status: \"{}\"}}) {{_docID}}}}",
                        escape_graphql_string(&identity.owner_did), escape_graphql_string(request.session_id.as_deref().unwrap()), escape_graphql_string(&status))).await.unwrap();
                }
                OutcomeAction::Recover { commit } => {
                    if commit {
                        durable::recover_outcomes(&node, "owner-a", agent.as_ref())
                            .await
                            .unwrap();
                    } else {
                        let result: anyhow::Result<()> = access
                            .transact_write("test.outcome_publication_rollback", |txn| {
                                Box::pin(async move {
                                    durable::recover_outcomes_in_txn(txn, "owner-a").await?;
                                    anyhow::bail!("injected outcome transaction crash")
                                })
                            })
                            .await;
                        assert!(result.is_err(), "{name}");
                    }
                }
            }
            let post = observed_delivery_state(&access, FireIdentity::clone).await;
            let response = access
                .execute("{ FireOutcome { handoff_id terminal_state } AgentRequest { _docID } Goal { _docID } }")
                .await
                .unwrap();
            assert_eq!(
                response["data"]["Goal"].as_array().unwrap().len(),
                post["goals"].as_array().unwrap().len(),
                "{name} step {index}: every Goal is bound to an admitted fire"
            );
            assert_eq!(
                response["data"]["FireOutcome"].as_array().unwrap().len(),
                post["outcomes"].as_array().unwrap().len(),
                "{name} step {index}: every FireOutcome belongs to a receipt"
            );
            assert_eq!(
                response["data"]["AgentRequest"].as_array().unwrap().len(),
                post["requests"].as_array().unwrap().len(),
                "{name} step {index}: every AgentRequest belongs to a receipt"
            );
            let published = post["outcomes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|identity| !pre["outcomes"].as_array().unwrap().contains(identity))
                .map(|identity| {
                    let identity: FireIdentity = serde_json::from_value(identity.clone()).unwrap();
                    let stored = response["data"]["FireOutcome"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|row| row["handoff_id"] == identity.outcome_id())
                        .unwrap()["terminal_state"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    let reason = if terminal_states.get(&identity.request_id()) == Some(&stored) {
                        "request_terminal".to_owned()
                    } else {
                        stored
                    };
                    serde_json::json!({"identity": identity, "reason": reason})
                })
                .collect::<Vec<_>>();
            steps.push(serde_json::json!({
                "action": wire, "pre": pre, "post": post, "published": published,
            }));
            pre = post;
        }
        case.check(gents_lean_vocab::family::recode(
            &serde_json::json!({ "steps": steps }),
        ));
    }
}

#[derive(Clone, Deserialize)]
struct Arrival {
    position: String,
    identity: FireIdentity,
}

async fn create_arrival_source(
    access: &gents_store::config_client::ConfigAccess,
    label: &str,
    eligible: bool,
) -> String {
    let response = access
        .write(
            "test.arrival_document",
            &format!(
                "mutation {{ create_Work(input: {{label: \"{}\", eligible: {eligible}}}) {{ _docID }} }}",
                escape_graphql_string(label),
            ),
        )
        .await
        .unwrap();
    gents_store::graphql::created_doc_id(&response, "Work").unwrap()
}

fn handoff_consumer() -> gents_protocol::event_delivery::EventConsumer {
    gents_protocol::event_delivery::EventConsumer::Trigger {
        trigger_id: "handoff".into(),
    }
}

/// Whether the consumer's arrival cursor exists, read before `load_or_seed`
/// could create it.
async fn arrival_cursor_seeded(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    consumer: &gents_protocol::event_delivery::EventConsumer,
) -> bool {
    access
        .transact_write("test.read_arrival_cursor_seeded", |txn| {
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    gents_documents::event_source_cursor::load_for_source(
                        txn, owner, consumer, "Work",
                    )
                    .await?
                    .is_some(),
                )
            })
        })
        .await
        .unwrap()
}

async fn saved_arrival_cursor(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
) -> String {
    access
        .transact_write("test.read_arrival_cursor", |txn| {
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    gents_documents::event_consumer::load_or_seed(txn, owner, &handoff_consumer())
                        .await?
                        .cursor
                        .after,
                )
            })
        })
        .await
        .unwrap()
}

#[nuclei::test]
async fn generated_arrival_checkpoints_preserve_committed_delivery_across_crashes() {
    use gents_documents::apply_desired_state_plan;
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::config_client::{ConfigAccess, NodePermission};
    use gents_store::identity::NodeIdentity as _;
    for case in gents_lean_vocab::families::trigger_delivery_arrival_cursor::cases() {
        let input = &case.input;
        let name = &input.name;
        let db = gents_store::test_support::TestStore::start(
            "arrival-checkpoints",
            gents_observe::lifecycle_hooks::composition(),
        )
        .await;
        let node = db.node.clone();
        let root = gents_store::test_support::held_runtime_identity(db.node_identity.did());
        let owner = root.did();
        let binding = gents_store::identity::provision_agent_identity(&root).unwrap();
        gents_inference::test_support::install_test_agent_binding(
            &node, owner, "trigger", &binding,
        )
        .await;
        let selected = gents_store::identity::resolve_agent_identity(&root, &binding).unwrap();
        let access = ConfigAccess::local_as(node.clone(), ::identity::Did::new(owner).unwrap());
        for permission in [
            NodePermission::DocumentRead,
            NodePermission::CollectionGet,
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
            NodePermission::DacRelationDelete,
        ] {
            access
                .grant_node_permission(
                    &::identity::Did::new(&binding.agent_did).unwrap(),
                    permission,
                )
                .await
                .unwrap();
        }
        let agent = ConfigAccess::local_managed_agent(
            node.clone(),
            ::identity::Did::new(&binding.agent_did).unwrap(),
            selected.as_ref(),
        )
        .unwrap();
        access
            .add_collection("type Work { label: String eligible: Boolean }")
            .await
            .unwrap();
        let source: Vec<Arrival> = gents_lean_vocab::family::recode(&input.source);
        let seed_head = input.seed_head.parse::<usize>().unwrap();
        let mut documents = std::collections::BTreeMap::new();
        for entry in source.iter().take(seed_head) {
            documents.insert(
                entry.identity.source_doc_id.clone(),
                create_arrival_source(
                    &access,
                    &entry.identity.source_doc_id,
                    input.source_eligible[entry.position.parse::<usize>().unwrap() - 1],
                )
                .await,
            );
        }
        let plan = DesiredStateApplyPlan::new([
            (gents_store::collection::Collection::Task, serde_json::json!({"node_did":owner,"task_id":"contract-task",
                "agent_did":binding.agent_did,"prompt_template":"contract task"})),
            (gents_store::collection::Collection::EventSource, serde_json::json!({"node_did":owner,"event_source_id":"source",
                "source_collection":"Work","event_kind":"created","filter":"{eligible: {_eq: true}}"})),
            (gents_store::collection::Collection::Trigger, serde_json::json!({"node_did":owner,"trigger_id":"handoff",
                "task_id":"contract-task","source":{"kind":"event","event_source_id":"source"},
                "enabled":input.enabled,"concurrency":input.mode})),
        ].into_iter().map(|(collection, value)| DesiredStateApplyDocument {collection, add: value.clone(), update: value}).collect()).unwrap();
        access
            .transact_write("test.arrival_config", |txn| {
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
        assert_eq!(
            saved_arrival_cursor(&agent, owner).await,
            input.seed_head,
            "{name}"
        );
        for entry in source.iter().skip(seed_head) {
            documents.insert(
                entry.identity.source_doc_id.clone(),
                create_arrival_source(
                    &access,
                    &entry.identity.source_doc_id,
                    input.source_eligible[entry.position.parse::<usize>().unwrap() - 1],
                )
                .await,
            );
        }
        if let Some(prior_after) = &input.prior_after {
            agent
                .transact_write("test.prior_checkpoint", |txn| {
                    Box::pin(async move {
                        gents_documents::event_consumer::advance(
                            txn,
                            owner,
                            &handoff_consumer(),
                            "Work",
                            prior_after,
                        )
                        .await
                    })
                })
                .await
                .unwrap();
        }
        let pre_seeded = arrival_cursor_seeded(&agent, owner, &handoff_consumer()).await;
        let pre_after = saved_arrival_cursor(&agent, owner).await;
        let adapt_fire = |mut fire: Fire| {
            fire.identity.owner_did = owner.to_owned();
            fire.identity.source_doc_id = documents[&fire.identity.source_doc_id].clone();
            fire
        };
        let pre: State = gents_lean_vocab::family::recode(&input.pre);
        for (index, request) in pre.requests.iter().enumerate() {
            let receipt = receipt(&adapt_fire(request.fire.clone()), index);
            let create = build_fire_request(&receipt, selected.as_ref())
                .await
                .unwrap();
            agent
                .transact_write("test.prior_arrival_admission", |txn| {
                    let (receipt, create) = (&receipt, &create);
                    Box::pin(async move {
                        durable::stage_task_delivery_in_txn(txn, receipt, true, true, create)
                            .await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
                .unwrap();
        }
        if let Some(commit) = input.admission_commit {
            let receipt = receipt(
                &adapt_fire(gents_lean_vocab::family::recode(&input.fire)),
                pre.requests.len(),
            );
            let create = build_fire_request(&receipt, selected.as_ref())
                .await
                .unwrap();
            let admitted: anyhow::Result<()> = agent
                .transact_write("test.arrival_admission_crash", |txn| {
                    let (receipt, create) = (&receipt, &create);
                    Box::pin(async move {
                        durable::stage_task_delivery_in_txn(txn, receipt, true, true, create)
                            .await?;
                        anyhow::ensure!(commit, "injected crash before receipt/request commit");
                        Ok(())
                    })
                })
                .await;
            assert_eq!(admitted.is_ok(), commit, "{name}: {admitted:?}");
        }
        let entry: Arrival = gents_lean_vocab::family::recode(&input.entry);
        let busy = input.busy;
        let probed = std::sync::Mutex::new(None);
        let probe: anyhow::Result<()> = agent
            .transact_write("test.arrival_checkpoint_probe", |txn| {
                let (entry, probed) = (&entry, &probed);
                Box::pin(async move {
                    let accepted = gents_documents::event_consumer::checkpoint_prefix(
                        txn,
                        owner,
                        &handoff_consumer(),
                        "Work",
                        &entry.position,
                        busy,
                    )
                    .await?;
                    *probed.lock().unwrap() = Some(accepted);
                    anyhow::bail!("checkpoint probe rolls back")
                })
            })
            .await;
        assert!(probe.is_err());
        let acknowledgment_allowed = probed.into_inner().unwrap().unwrap();
        let checkpoint_succeeds = if let Some(commit) = input.checkpoint_commit {
            let checkpointed: anyhow::Result<bool> = agent
                .transact_write("test.arrival_checkpoint_crash", |txn| {
                    let entry = &entry;
                    Box::pin(async move {
                        let accepted = gents_documents::event_consumer::checkpoint_prefix(
                            txn,
                            owner,
                            &handoff_consumer(),
                            "Work",
                            &entry.position,
                            busy,
                        )
                        .await?;
                        anyhow::ensure!(commit, "injected crash before checkpoint commit");
                        Ok(accepted)
                    })
                })
                .await;
            Some(if commit {
                checkpointed.unwrap_or_else(|error| {
                    panic!("{name}: unexpected checkpoint error: {error:#}")
                })
            } else {
                let error = checkpointed.expect_err("injected checkpoint must roll back");
                assert!(
                    format!("{error:#}").contains("injected crash before checkpoint commit"),
                    "{name}: unexpected rollback error: {error:#}"
                );
                false
            })
        } else {
            None
        };
        let post_seeded = arrival_cursor_seeded(&agent, owner, &handoff_consumer()).await;
        let after = saved_arrival_cursor(&agent, owner).await;
        let page = access.execute(&format!(
            "{{ _documentArrivals(collection: \"Work\", after: \"{}\", limit: 128) {{ entries {{ cursor docID }} }} }}",
            escape_graphql_string(&after),
        )).await.unwrap();
        let modeled_identity = |doc_id: &str| {
            source
                .iter()
                .find(|entry| documents[&entry.identity.source_doc_id] == doc_id)
                .unwrap()
                .identity
                .clone()
        };
        let journal_after = page["data"]["_documentArrivals"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "position": entry["cursor"],
                    "identity": modeled_identity(entry["docID"].as_str().unwrap()),
                })
            })
            .collect::<Vec<_>>();
        let post = observed_delivery_state(&agent, |id| {
            let mut id = id.clone();
            if id.owner_did == owner {
                id.owner_did = source[0].identity.owner_did.clone();
            }
            if let Some(entry) = source.iter().find(|entry| {
                documents.get(&entry.identity.source_doc_id) == Some(&id.source_doc_id)
            }) {
                id.source_doc_id = entry.identity.source_doc_id.clone();
            }
            id
        })
        .await;
        case.check(gents_lean_vocab::family::recode(&serde_json::json!({
            "pre_cursor": {"seeded": pre_seeded, "after": pre_after},
            "post_cursor": {"seeded": post_seeded, "after": after},
            "post": post,
            "checkpoint_succeeds": checkpoint_succeeds,
            "acknowledgment_allowed": acknowledgment_allowed,
            "journal_after": journal_after,
        })));
        node.shutdown().await.expect("node shutdown");
    }
}

fn handoff_binding() -> gents_protocol::event_delivery::EventConsumer {
    gents_protocol::event_delivery::EventConsumer::CallbackBinding {
        binding_id: "handoff".into(),
    }
}

async fn admit_callback_arrival(
    node: &std::sync::Arc<defra_node::Node>,
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    agent_did: &str,
    doc_id: &str,
    version: &str,
) {
    let mut invocation = crate::triggers::callback::create_pending_invocation(
        node,
        access,
        &crate::triggers::callback::CallbackInvocationDoc {
            input: serde_json::json!({}),
            invocation_id: uuid::Uuid::new_v4().to_string(),
            agent_did: agent_did.to_owned(),
            owner_node_did: owner.into(),
            callback_id: "callback".into(),
            configuration_generation: None,
            claimed_callback: None,
            origin: gents_documents::CallbackInvocationOrigin::Event {
                binding_id: "handoff".into(),
                source_collection: "Work".into(),
                source_doc_id: doc_id.into(),
                source_version: Some(version.into()),
            },
            idempotency_key: gents_protocol::trigger_delivery::idempotency_key(
                "handoff", "Work", doc_id,
            ),
            caused_by_correlation: None,
            lifecycle_state: crate::triggers::callback::LIFECYCLE_PENDING.into(),
            attempts: Some(0),
            action_plan: None,
            action_journal: None,
            error: None,
            claimed_at: None,
            created_at: None,
        },
    )
    .await
    .unwrap();
    if invocation.claimed_at.is_none() {
        invocation.lifecycle_state = crate::triggers::callback::LIFECYCLE_CLAIMED.into();
        invocation.claimed_at = Some("2030-01-01T00:00:00Z".into());
        invocation.claimed_callback = Some(
            serde_json::json!({
                "node_did": owner, "callback_id": "callback", "enabled": true,
                "handler": {"kind": "built_in", "emitter": "create_workspace"}
            })
            .to_string(),
        );
        assert!(crate::triggers::callback::update_invocation(
            access,
            &invocation,
            Some(crate::triggers::callback::LIFECYCLE_PENDING),
        )
        .await
        .unwrap());
    }
}

#[nuclei::test]
async fn generated_callback_arrival_checkpoints_use_invocation_receipts() {
    use gents_documents::apply_desired_state_plan;
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::config_client::{ConfigAccess, NodePermission};
    for case in gents_lean_vocab::families::trigger_delivery_callback_cursor::cases() {
        let input = &case.input;
        let name = &input.name;
        use gents_store::identity::NodeIdentity as _;
        let db = gents_store::test_support::TestStore::start(
            "callback-checkpoints",
            gents_observe::lifecycle_hooks::composition(),
        )
        .await;
        let node = db.node.clone();
        let root = gents_store::test_support::held_runtime_identity(db.node_identity.did());
        let binding = gents_store::identity::provision_agent_identity(&root).unwrap();
        let owner = root.did();
        gents_inference::test_support::install_test_agent_binding(
            &node, owner, "callback", &binding,
        )
        .await;
        let agent = gents_store::identity::resolve_agent_identity(&root, &binding).unwrap();
        let agent_access = ConfigAccess::local_managed_agent(
            node.clone(),
            ::identity::Did::new(&binding.agent_did).unwrap(),
            agent.as_ref(),
        )
        .unwrap();
        let access = ConfigAccess::local_as(node.clone(), ::identity::Did::new(owner).unwrap());
        for permission in [
            NodePermission::DocumentRead,
            NodePermission::CollectionGet,
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
            NodePermission::DacRelationDelete,
        ] {
            access
                .grant_node_permission(
                    &::identity::Did::new(&binding.agent_did).unwrap(),
                    permission,
                )
                .await
                .unwrap();
        }
        access
            .add_collection("type Work { label: String eligible: Boolean }")
            .await
            .unwrap();
        let source: Vec<Arrival> = gents_lean_vocab::family::recode(&input.source);
        let seed_head: usize = input.seed_head.parse().unwrap();
        let eligible = input.matches_filter;
        let mut documents = std::collections::BTreeMap::new();
        for entry in source.iter().take(seed_head) {
            let label = &entry.identity.source_doc_id;
            documents.insert(
                label.clone(),
                create_arrival_source(&access, label, eligible).await,
            );
        }
        let binding_enabled = input.binding_enabled;
        let callback_enabled = input.callback_enabled;
        let plan = DesiredStateApplyPlan::new([
            (gents_store::collection::Collection::Callback, serde_json::json!({"node_did":owner,"callback_id":"callback",
                "enabled":callback_enabled,"handler":{"kind":"built_in","emitter":"create_workspace"}})),
            (gents_store::collection::Collection::EventSource, serde_json::json!({"node_did":owner,"event_source_id":"source",
                "source_collection":"Work","event_kind":"created","filter":"{eligible: {_eq: true}}"})),
            (gents_store::collection::Collection::CallbackBinding, serde_json::json!({"node_did":owner,"binding_id":"handoff",
                "agent_did":binding.agent_did,"event_source_id":"source","callback_id":"callback","enabled":binding_enabled})),
        ].into_iter().map(|(collection, value)| DesiredStateApplyDocument {collection, add: value.clone(), update: value}).collect()).unwrap();
        access
            .transact_write("test.callback_arrival_config", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await?;
                    gents_documents::event_consumer::load_or_seed(txn, owner, &handoff_binding())
                        .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
        let saved = || {
            let access = agent_access.clone();
            async move {
                access
                    .transact_write("test.read_callback_cursor", |txn| {
                        Box::pin(async move {
                            Ok::<_, anyhow::Error>(
                                gents_documents::event_consumer::load_or_seed(
                                    txn,
                                    owner,
                                    &handoff_binding(),
                                )
                                .await?
                                .cursor
                                .after,
                            )
                        })
                    })
                    .await
                    .unwrap()
            }
        };
        assert_eq!(saved().await, input.seed_head, "{name}");
        for entry in source.iter().skip(seed_head) {
            let label = &entry.identity.source_doc_id;
            documents.insert(
                label.clone(),
                create_arrival_source(&access, label, eligible).await,
            );
        }
        if let Some(prior_after) = &input.prior_after {
            agent_access
                .transact_write("test.prior_callback_checkpoint", |txn| {
                    Box::pin(async move {
                        gents_documents::event_consumer::advance(
                            txn,
                            owner,
                            &handoff_binding(),
                            "Work",
                            prior_after,
                        )
                        .await
                    })
                })
                .await
                .unwrap();
        }
        let pre_seeded = arrival_cursor_seeded(&agent_access, owner, &handoff_binding()).await;
        let pre_after = saved().await;
        for receipt in gents_lean_vocab::family::recode::<_, Vec<FireIdentity>>(&input.pre_receipts)
        {
            admit_callback_arrival(
                &node,
                &agent_access,
                owner,
                &binding.agent_did,
                &documents[&receipt.source_doc_id],
                "v1",
            )
            .await;
        }
        let entry: Arrival = gents_lean_vocab::family::recode(&input.entry);
        let doc_id = documents[&entry.identity.source_doc_id].clone();
        if input.admission_commit == Some(true) {
            admit_callback_arrival(
                &node,
                &agent_access,
                owner,
                &binding.agent_did,
                &doc_id,
                "v1",
            )
            .await;
            if input.edit_after_admission {
                access
                    .write(
                        "test.callback_arrival_edit",
                        &format!(
                            "mutation {{ update_Work(docID: \"{}\", input: {{label: \"edited\"}}) {{ _docID }} }}",
                            escape_graphql_string(&doc_id)
                        ),
                    )
                    .await
                    .unwrap();
                admit_callback_arrival(
                    &node,
                    &agent_access,
                    owner,
                    &binding.agent_did,
                    &doc_id,
                    "v2",
                )
                .await;
            }
        }
        let checkpoint_succeeds = if let Some(commit) = input.checkpoint_commit {
            let checkpointed: anyhow::Result<bool> = agent_access
                .transact_write("test.callback_checkpoint_crash", |txn| {
                    let entry = &entry;
                    Box::pin(async move {
                        let accepted = gents_documents::event_consumer::checkpoint_prefix(
                            txn,
                            owner,
                            &handoff_binding(),
                            "Work",
                            &entry.position,
                            false,
                        )
                        .await?;
                        anyhow::ensure!(commit, "injected crash before checkpoint commit");
                        Ok(accepted)
                    })
                })
                .await;
            Some(if commit {
                checkpointed.unwrap_or_else(|error| panic!("{name}: checkpoint error: {error:#}"))
            } else {
                assert!(
                    checkpointed.is_err(),
                    "{name}: injected checkpoint must roll back"
                );
                false
            })
        } else {
            None
        };
        let post_seeded = arrival_cursor_seeded(&agent_access, owner, &handoff_binding()).await;
        let after = saved().await;
        let page = access.execute(&format!(
            "{{ _documentArrivals(collection: \"Work\", after: \"{}\", limit: 128) {{ entries {{ cursor docID }} }} }}",
            escape_graphql_string(&after),
        )).await.unwrap();
        let modeled_identity = |doc_id: &str| {
            source
                .iter()
                .find(|entry| documents[&entry.identity.source_doc_id] == doc_id)
                .unwrap()
                .identity
                .clone()
        };
        let journal_after = page["data"]["_documentArrivals"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "position": entry["cursor"],
                    "identity": modeled_identity(entry["docID"].as_str().unwrap()),
                })
            })
            .collect::<Vec<_>>();
        let invocations = agent_access
            .execute("{ CallbackInvocation { origin } }")
            .await
            .unwrap();
        let mut receipts = invocations["data"]["CallbackInvocation"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let origin: serde_json::Value = match &row["origin"] {
                    serde_json::Value::String(text) => serde_json::from_str(text).unwrap(),
                    other => other.clone(),
                };
                modeled_identity(origin["source_doc_id"].as_str().unwrap())
            })
            .collect::<Vec<_>>();
        receipts.sort_by_key(|identity| {
            source
                .iter()
                .position(|entry| entry.identity == *identity)
                .unwrap()
        });
        case.check(gents_lean_vocab::family::recode(&serde_json::json!({
            "pre_cursor": {"seeded": pre_seeded, "after": pre_after},
            "post_cursor": {"seeded": post_seeded, "after": after},
            "post_receipts": receipts,
            "checkpoint_succeeds": checkpoint_succeeds,
            "journal_after": journal_after,
        })));
        node.shutdown().await.expect("node shutdown");
    }
}

fn trigger_with_options(
    template: Option<&str>,
    create_session: Option<bool>,
    budget: Option<u32>,
    receipted: bool,
) -> gents_documents::Trigger {
    let source = if receipted {
        serde_json::json!({"kind": "event", "event_source_id": "s"})
    } else {
        serde_json::json!({"kind": "schedule", "schedule_id": "s"})
    };
    serde_json::from_value(serde_json::json!({
        "node_did": "did:key:zOwner", "trigger_id": "t", "task_id": "task",
        "source": source,
        "session_id_template": template,
        "create_session": create_session,
        "max_fires_per_hour": budget,
    }))
    .unwrap()
}

#[test]
fn generated_session_key_cases_match_admission_and_config() {
    gents_lean_vocab::families::trigger_delivery_session_config::replay(|case| {
        let trigger = trigger_with_options(
            case.template.as_deref(),
            Some(case.create_session),
            None,
            true,
        );
        gents_lean_vocab::families::trigger_delivery_session_config::SessionConfigOutput {
            allowed: trigger.validate_options(false).is_ok(),
        }
    });
}

/// A signed Node whose Agent admits fires of the User-owned Trigger `handoff`.
async fn budget_fixture(
    name: &str,
) -> (
    gents_store::test_support::TestStore,
    gents_store::config_client::ConfigAccess,
    gents_store::config_client::ConfigAccess,
    ProductionMaterializer,
    ResolvedTask,
    String,
    String,
) {
    let (db, _user, client, behavior) = signed_materializer_agent(name).await;
    let owner = behavior.node_did().to_owned();
    let agent_did = behavior.agent_did.clone();
    let config = serde_json::from_value(serde_json::json!({
        "node":{"node_did":owner},
        "default_agent_selection":{"node_did":owner,"default_agent_did":agent_did},
        "tasks":[{"node_did":owner,"task_id":"budget-task","agent_did":agent_did,"prompt_template":"work"}],
        "schedules":[{"node_did":owner,"schedule_id":"s","cadence":{"kind":"interval","interval_secs":60}}],
        "triggers":[{"node_did":owner,"trigger_id":"handoff","task_id":"budget-task","source":{"kind":"schedule","schedule_id":"s"}}]
    }))
    .unwrap();
    let trigger_doc = apply_user_config(&client, &config, "handoff").await;
    let agent = agent_access(&db.node, &behavior);
    let task = ResolvedTask {
        task_id: "budget-task".into(),
        agent_did,
        ..resolved_task("work")
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior,
        RapidHashMap::from_iter([(
            "handoff".to_owned(),
            resolved_schedule("handoff", task.clone()),
        )]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(db.node.clone(), rx);
    (db, client, agent, materializer, task, owner, trigger_doc)
}

fn budget_fire(owner: &str, document: &str, created_at: String) -> TriggerFire {
    let identity = FireIdentity {
        owner_did: owner.to_owned(),
        trigger_id: "handoff".into(),
        source_collection: "Schedule".into(),
        source_doc_id: document.to_owned(),
    };
    TriggerFire {
        fire_key: identity.fire_key(),
        request_id: identity.request_id(),
        session_id: identity.session_id(),
        identity,
        task_id: "budget-task".into(),
        goal_id: None,
        goal_objective: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        goal_assignment_applied: false,
        emit_outcome: false,
        queued_serial: false,
        source_handoff_id: None,
        reply_session_id: None,
        shard_id: None,
        attempt: None,
        created_at,
    }
}

const BUDGET_NOW: &str = "2030-01-01T12:00:00Z";

async fn seed_receipt(
    agent: &gents_store::config_client::ConfigAccess,
    fire: &TriggerFire,
) -> bool {
    agent
        .transact_write("test.budget_receipt", |txn| {
            Box::pin(async {
                gents_session::test_support::stage_agent_owned_session_in_txn(
                    txn,
                    &fire.identity.owner_did,
                    &fire.session_id,
                    None,
                    &fire.created_at,
                )
                .await?;
                durable::stage_fire_receipt(txn, fire).await
            })
        })
        .await
        .unwrap()
}

async fn file_foreign_receipt(
    client: &gents_store::config_client::ConfigAccess,
    owner: &str,
    agent_did: &str,
    fire: &TriggerFire,
) {
    let mut receipt = serde_json::to_value(fire).unwrap();
    receipt["actor_did"] = agent_did.into();
    receipt["fire_sequence"] = 0.into();
    let kind = ("TriggerFire", gents_protocol::schemas::TRIGGER_FIRE);
    gents_session::test_support::file_row(client, owner, "elsewhere", agent_did, kind, receipt)
        .await;
}

/// A receipt admits a fire only for the actor who filed it, and a number it
/// holds in another actor's name is skipped rather than reused.
#[nuclei::test]
async fn a_receipt_another_actor_filed_admits_no_fire() {
    let (_db, client, agent, _materializer, task, owner, _trigger) =
        budget_fixture("receipt-of-another-actor").await;
    let fire = budget_fire(&owner, "doc", BUDGET_NOW.to_owned());
    file_foreign_receipt(&client, &owner, &task.agent_did, &fire).await;

    assert!(seed_receipt(&agent, &fire).await);
    assert!(!seed_receipt(&agent, &fire).await);
}

/// Another actor's receipt and requests naming a fire, its Trigger and its
/// Agent neither recover the fire, gate it, count as it nor stop it.
#[nuclei::test]
async fn rows_another_actor_filed_leave_a_fire_alone() {
    let (_db, client, agent, materializer, task, owner, trigger_doc) =
        budget_fixture("rows-of-another-actor").await;
    let agent_did = task.agent_did.as_str();
    let fire = budget_fire(&owner, "doc", BUDGET_NOW.to_owned());
    let goal_fire =
        gents_observe::goal::task_goal_fire_identity(&owner, &task.task_id, &fire.fire_key);
    file_foreign_receipt(&client, &owner, agent_did, &fire).await;
    for (request_id, retry_key, state) in [
        (&fire.request_id, &fire.fire_key, "completed"),
        (&goal_fire.request_id, &goal_fire.retry_key, "processing"),
    ] {
        let request = serde_json::json!({
            "request_id": request_id, "retry_key": retry_key, "purpose": "normal",
            "node_did": owner, "agent_did": agent_did, "session_id": fire.session_id,
            "content": "foreign", "lifecycle_state": state, "created_at": BUDGET_NOW,
            "caused_by_trigger_id": "handoff", "caused_by_trigger_kind": "schedule",
        });
        let kind = ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST);
        gents_session::test_support::file_row(
            &client,
            &owner,
            "elsewhere",
            agent_did,
            kind,
            request,
        )
        .await;
    }
    let seen = agent
        .execute(r#"{ AgentRequest(filter: {caused_by_trigger_id: {_eq: "handoff"}}) { _docID } TriggerFire { _docID } }"#)
        .await
        .unwrap();
    assert_eq!(seen["data"]["AgentRequest"].as_array().unwrap().len(), 2);
    assert_eq!(seen["data"]["TriggerFire"].as_array().unwrap().len(), 1);

    let recover = || materializer.recover_admitted_fire(&fire.identity, &task);
    assert_eq!(recover().await.unwrap(), None);
    assert_eq!(
        materializer
            .recover_goal_task_fire(&task, &fire.fire_key)
            .await
            .unwrap(),
        None
    );
    assert!(!materializer
        .has_materialized_group_request(&owner, "handoff", &fire.fire_key)
        .await
        .unwrap());
    assert!(!materializer
        .has_active_runtime_request_for_trigger(&owner, "handoff", None)
        .await
        .unwrap());

    let prepared = durable::PreparedFire {
        receipt: fire.clone(),
        target_existing: false,
        create_session: false,
        replace_prior: true,
        event_source_generation: None,
        max_fires_per_hour: 5,
    };
    let admitted = materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some("handoff"),
            trigger_kind: TriggerKind::Schedule,
            trigger_doc_id: Some(&trigger_doc),
            source_doc_id: None,
            correlation: None,
            trigger_context: None,
            rendered_prompt: "work",
            rendered_goal_objective: None,
            durable_fire_key: &fire.fire_key,
            delivery: Some(&prepared),
            prepared_ids: None,
        })
        .await
        .unwrap();
    assert_eq!(admitted, fire.request_id);
    assert_eq!(recover().await.unwrap(), Some(fire.request_id.clone()));
    assert!(materializer
        .has_active_runtime_request_for_trigger(&owner, "handoff", None)
        .await
        .unwrap());
}

#[nuclei::test]
async fn generated_fire_budget_cases_stop_at_the_modeled_receipt_count() {
    let now = chrono::DateTime::parse_from_rfc3339(BUDGET_NOW).unwrap();
    for case in gents_lean_vocab::families::trigger_delivery_fire_budget_admission::cases() {
        let input = &case.input;
        let name = input.name.as_str();
        let (_db, client, agent, materializer, task, owner, trigger_doc) =
            budget_fixture(&format!("fire-budget-{name}")).await;
        let budget = trigger_with_options(None, None, input.configured.map(|v| v as u32), true)
            .effective_max_fires_per_hour();
        let current = budget_fire(&owner, "budget-fire", BUDGET_NOW.to_owned());
        let prepared = durable::PreparedFire {
            receipt: current.clone(),
            target_existing: false,
            create_session: false,
            replace_prior: false,
            event_source_generation: None,
            max_fires_per_hour: budget,
        };
        let materialize = || {
            materializer.materialize(FireMaterialization {
                task: &task,
                trigger_id: Some("handoff"),
                trigger_kind: TriggerKind::Schedule,
                trigger_doc_id: Some(&trigger_doc),
                source_doc_id: None,
                correlation: None,
                trigger_context: None,
                rendered_prompt: "work",
                rendered_goal_objective: None,
                durable_fire_key: &prepared.receipt.fire_key,
                delivery: Some(&prepared),
                prepared_ids: None,
            })
        };
        if input.replay {
            materialize().await.unwrap();
        }
        for (index, age) in input.prior_ages.iter().enumerate() {
            let at = now - chrono::Duration::seconds(*age as i64);
            let prior = budget_fire(
                &owner,
                &format!("prior-{index}"),
                at.to_rfc3339_opts(SecondsFormat::Secs, true),
            );
            seed_receipt(&agent, &prior).await;
        }
        let result = materialize().await;
        let admitted = result.is_ok();
        let exhausted = result
            .as_ref()
            .err()
            .is_some_and(|error| matches!(error, MaterializeError::BudgetExhausted(_)));
        let row = client
            .execute(r#"{ Trigger(filter: {trigger_id: {_eq: "handoff"}}) { enabled last_status last_error } }"#)
            .await
            .unwrap();
        let row = &row["data"]["Trigger"][0];
        if exhausted {
            assert!(
                row["last_error"]
                    .as_str()
                    .is_some_and(|error| error.contains("max_fires_per_hour")),
                "{name}: {row}"
            );
        }
        case.check(
            gents_lean_vocab::families::trigger_delivery_fire_budget_admission::FireBudgetOutput {
                budget: u64::from(budget),
                admitted,
                exhausted,
                stopped: row["enabled"].as_bool() == Some(false),
                status: row["last_status"].as_str().map(str::to_owned),
            },
        );
    }
}

/// Lean `Triggers.FireBudget.concurrent_admission_preserves_bound`: two fires
/// of one Trigger admitted against a budget of two with one receipt already in
/// the window. Even when a competing receipt commits via `stage_fire_receipt`
/// outside the in-process per-Trigger lock while the first admission is open,
/// the first aborts on the unique receipt sequence index, retries on a fresh
/// count, and is refused. Two receipts are in the window.
#[nuclei::test]
async fn concurrent_fire_admissions_stay_within_the_budget() {
    let (_db, _client, agent, materializer, task, owner, trigger_doc) =
        budget_fixture("concurrent-fire-budget").await;
    let now = chrono::DateTime::parse_from_rfc3339(BUDGET_NOW).unwrap();
    seed_receipt(
        &agent,
        &budget_fire(
            &owner,
            "seeded",
            (now - chrono::Duration::seconds(60)).to_rfc3339_opts(SecondsFormat::Secs, true),
        ),
    )
    .await;
    let prepared = |document: &str| durable::PreparedFire {
        receipt: budget_fire(&owner, document, BUDGET_NOW.to_owned()),
        target_existing: false,
        create_session: false,
        replace_prior: false,
        event_source_generation: None,
        max_fires_per_hour: 2,
    };
    let (first, second) = (prepared("first"), prepared("second"));
    let materialize = |prepared: &durable::PreparedFire| {
        let prepared = prepared.clone();
        let materializer = &materializer;
        let task = &task;
        let trigger_doc = &trigger_doc;
        async move {
            materializer
                .materialize(FireMaterialization {
                    task,
                    trigger_id: Some("handoff"),
                    trigger_kind: TriggerKind::Schedule,
                    trigger_doc_id: Some(trigger_doc),
                    source_doc_id: None,
                    correlation: None,
                    trigger_context: None,
                    rendered_prompt: "work",
                    rendered_goal_objective: None,
                    durable_fire_key: &prepared.receipt.fire_key,
                    delivery: Some(&prepared),
                    prepared_ids: None,
                })
                .await
        }
    };
    let (first_result, paused) =
        gents_store::config_client::ConfigApplyTxn::with_concurrent_write_before_commit(
            materialize(&first),
            async {
                seed_receipt(&agent, &second.receipt).await;
            },
        )
        .await;
    assert!(paused, "the second receipt must commit inside the first");
    assert!(
        matches!(first_result, Err(MaterializeError::BudgetExhausted(_))),
        "{first_result:?}"
    );
    let receipts = agent
        .execute(r#"{ TriggerFire(filter: {trigger_id: {_eq: "handoff"}}) { fire_sequence } }"#)
        .await
        .unwrap();
    assert_eq!(
        receipts["data"]["TriggerFire"].as_array().unwrap().len(),
        2,
        "{receipts}"
    );
}

/// Lean `Triggers.FireBudget.actor_scoped_sequence_admits_after_retarget`:
/// firing a Trigger as Agent A commits `fire_sequence = 0` under Agent A's
/// `children` ACP scope; re-targeting the Trigger's Task to Agent B (who
/// cannot read Agent A's `TriggerFire` under ACP) admits cleanly without a
/// `UNIQUE_CONSTRAINT_VIOLATION` loop and advances monotonically for Agent B.
#[nuclei::test]
async fn retargeting_trigger_to_another_agent_admits_without_unique_sequence_conflict() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "retarget-trigger-fire-seq",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let binding_a = gents_inference::test_support::default_agent(&signed_home).await;
    let binding_b = signed_home
        .create_agent("Agent B", &gents_inference::resolved::ProviderProfilePolicy)
        .await;
    let (db, _user, client) = signed_home.into_parts();
    let owner = db.node_identity.did().to_owned();
    let template =
        nuclei::task::spawn_blocking(|| integration_test_agent("materializer-template")).await;
    let runtime_node = Arc::new(gents_store::identity::RuntimeNode {
        node_did: owner.clone(),
        identity: db.node_identity.clone(),
        default_agent_did: binding_a.agent_did.clone(),
        display_name: None,
        enabled: true,
    });
    let resolve_behavior = |binding: &gents_protocol::agent_identity::AgentIdentityBinding| {
        let mut agent = (*template).clone();
        agent.agent_did = binding.agent_did.clone();
        agent.agent_identity =
            gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), binding)
                .unwrap();
        agent.node = runtime_node.clone();
        Arc::new(agent)
    };
    let agent_a_did = binding_a.agent_did.clone();
    let agent_b_did = binding_b.agent_did.clone();
    let agent_a_behavior = resolve_behavior(&binding_a);
    let agent_b_behavior = resolve_behavior(&binding_b);

    let config_for = |trigger_id: &str, target_did: &str| {
        serde_json::from_value(serde_json::json!({
            "node": {"node_did": owner},
            "default_agent_selection": {"node_did": owner, "default_agent_did": agent_a_did},
            "tasks": [{"node_did": owner, "task_id": format!("task-{trigger_id}"), "agent_did": target_did, "prompt_template": "work"}],
            "schedules": [{"node_did": owner, "schedule_id": format!("sched-{trigger_id}"), "cadence": {"kind": "interval", "interval_secs": 60}}],
            "triggers": [{"node_did": owner, "trigger_id": trigger_id, "task_id": format!("task-{trigger_id}"), "source": {"kind": "schedule", "schedule_id": format!("sched-{trigger_id}")}}]
        }))
        .unwrap()
    };

    let resolved = ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
        agent_a_did.clone(),
        vec![
            with_default_tools(agent_a_behavior.clone()),
            with_default_tools(agent_b_behavior.clone()),
        ],
        RapidHashMap::new(),
        RapidHashMap::new(),
        RapidHashMap::new(),
    )
    .with_node(agent_a_behavior.node.clone())
    .with_local_did(owner.clone());
    let (_tx, rx) = watch::channel(Arc::new(resolved.activate(1, RapidHashMap::new())));
    let materializer = ProductionMaterializer::new(db.node.clone(), rx);
    let agent_a_access = agent_access(&db.node, &agent_a_behavior);
    let agent_b_access = agent_access(&db.node, &agent_b_behavior);

    let base_time = chrono::DateTime::parse_from_rfc3339(BUDGET_NOW)
        .unwrap()
        .with_timezone(&chrono::Utc);

    for case in gents_lean_vocab::families::trigger_delivery_actor_scoped_fire_budget::cases() {
        let trigger_id = format!("handoff-{}", case.input.name);
        let task_id = format!("task-{trigger_id}");
        let budget = u32::try_from(case.input.budget).unwrap();
        let mut admitted = Vec::new();
        let mut exhausted_steps: u64 = 0;
        let mut saw_acp_isolation = false;

        for (step_idx, actor_label) in case.input.steps.iter().enumerate() {
            let (actor_did, actor_access) = match actor_label.as_str() {
                "agent-a" => (&agent_a_did, &agent_a_access),
                "agent-b" => (&agent_b_did, &agent_b_access),
                other => panic!("unknown modeled actor {other}"),
            };
            let trigger_doc =
                apply_user_config(&client, &config_for(&trigger_id, actor_did), &trigger_id).await;

            // On the first step targeting Agent B after Agent A has admitted, verify
            // real ACP isolation: Agent B cannot read Agent A's TriggerFire.
            if actor_label == "agent-b" && !saw_acp_isolation && !admitted.is_empty() {
                let visible_to_b = agent_b_access
                    .execute(&format!(
                        r#"{{ TriggerFire(filter: {{trigger_id: {{_eq: "{trigger_id}"}}}}) {{ fire_sequence actor_did }} }}"#
                    ))
                    .await
                    .unwrap();
                assert!(
                    visible_to_b["data"]["TriggerFire"]
                        .as_array()
                        .unwrap()
                        .is_empty(),
                    "Agent B must not read Agent A's TriggerFire under ACP: {visible_to_b}"
                );
                saw_acp_isolation = true;
            }

            let created_at = (base_time + chrono::Duration::seconds((step_idx as i64) * 10))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let identity = gents_protocol::trigger_delivery::FireIdentity::schedule(
                &owner,
                &trigger_id,
                &format!("doc-{step_idx}"),
            );
            let fire = durable::PreparedFire {
                receipt: gents_protocol::trigger_delivery::TriggerFire {
                    fire_key: identity.fire_key(),
                    request_id: identity.request_id(),
                    session_id: identity.session_id(),
                    identity,
                    task_id: task_id.clone(),
                    goal_id: None,
                    goal_objective: None,
                    goal_token_budget: None,
                    goal_max_infrastructure_retries: None,
                    goal_assignment_applied: false,
                    emit_outcome: false,
                    queued_serial: false,
                    source_handoff_id: None,
                    reply_session_id: None,
                    shard_id: None,
                    attempt: None,
                    created_at,
                },
                target_existing: false,
                create_session: false,
                replace_prior: false,
                event_source_generation: None,
                max_fires_per_hour: budget,
            };
            let task = ResolvedTask {
                task_id: task_id.clone(),
                agent_did: actor_did.clone(),
                ..resolved_task("work")
            };
            match materializer
                .materialize(FireMaterialization {
                    task: &task,
                    trigger_id: Some(&trigger_id),
                    trigger_kind: TriggerKind::Schedule,
                    trigger_doc_id: Some(&trigger_doc),
                    source_doc_id: None,
                    correlation: None,
                    trigger_context: None,
                    rendered_prompt: "work",
                    rendered_goal_objective: None,
                    durable_fire_key: &fire.receipt.fire_key,
                    delivery: Some(&fire),
                    prepared_ids: None,
                })
                .await
            {
                Ok(_) => {
                    let row = actor_access
                        .execute(&format!(
                            r#"{{ TriggerFire(filter: {{fire_key: {{_eq: "{}"}}}}) {{ fire_sequence actor_did }} }}"#,
                            gents_store::graphql::escape_graphql_string(&fire.receipt.fire_key)
                        ))
                        .await
                        .unwrap();
                    let receipts = row["data"]["TriggerFire"].as_array().unwrap();
                    assert_eq!(receipts.len(), 1, "{row}");
                    assert_eq!(receipts[0]["actor_did"].as_str(), Some(actor_did.as_str()));
                    let sequence = receipts[0]["fire_sequence"].as_u64().unwrap();
                    admitted.push(
                        gents_lean_vocab::families::trigger_delivery_actor_scoped_fire_budget::ActorFireBudgetEntry {
                            actor: actor_label.clone(),
                            sequence,
                        },
                    );
                }
                Err(MaterializeError::BudgetExhausted(_)) => {
                    exhausted_steps += 1;
                }
                Err(error) => {
                    panic!(
                        "case {} step {step_idx} ({actor_label}) failed unexpectedly: {error:?}",
                        case.input.name
                    );
                }
            }
        }

        case.check(
            gents_lean_vocab::families::trigger_delivery_actor_scoped_fire_budget::ActorFireBudgetOutput {
                admitted,
                exhausted_steps,
            },
        );
    }
}
