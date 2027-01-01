use super::admission_fixture::{
    completion_obligations, published_admission_with_owner, recovery_identities,
    PublishedAdmissionOptions,
};
use super::ToolCallLifecycle;
use gents_protocol::document_query::{
    fields::{
        agent_message, agent_output_segment, agent_request, agent_session, agent_tool_call,
        inference_call,
    },
    Create, Direction, Filter, Input, Query, QuerySet, Selection,
};
use gents_protocol::output::TerminalOutput;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequest;
use gents_protocol::tool_call::AwaitMode;
use gents_session::request::lifecycle::test_support::expire_observed_execution;
use gents_session::request::lifecycle::{
    recover_expired_generation_with_access_for_test, RecoveryFacts, RecoveryResult,
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use serde_json::Value;

const PROMPT_TOKENS: i64 = 17;
const COMPLETION_TOKENS: i64 = 5;

async fn seed_accounted_call(access: &ConfigAccess, request: &AgentRequest) {
    use gents_store::config_client::session_children::{
        session_child_binding_for_request_in_txn, SessionChildSource,
    };
    let input = Input::new()
        .set(inference_call::CALL_ID, "running-tool-inference")
        .set(inference_call::REQUEST_ID, request.request_id.as_str())
        .set(inference_call::REQUEST_DOC_ID, request.doc_id.as_str())
        .set(inference_call::SESSION_ID, request.session_id.as_str())
        .set(inference_call::AGENT_DID, request.agent_did.as_str())
        .set(inference_call::NODE_DID, request.node_did.as_str())
        .set(inference_call::CALL_KIND, "inference")
        .set(inference_call::CALL_SEQ, 1_i64)
        .set(inference_call::CALL_STATE, "completed")
        .set(inference_call::PROMPT_TOKENS, PROMPT_TOKENS)
        .set(inference_call::COMPLETION_TOKENS, COMPLETION_TOKENS);
    access
        .transact_write("test.seed_running_tool_inference_usage", |txn| {
            let input = input.clone();
            Box::pin(async move {
                let (session_doc, _) = session_child_binding_for_request_in_txn(
                    txn,
                    &request.node_did,
                    &request.session_id,
                    request.requester_did.as_deref(),
                    &request.doc_id,
                    SessionChildSource::Request(request.purpose),
                )
                .await?;
                let create =
                    Create::new(input.set(inference_call::FILED_UNDER_ID, session_doc.as_str()))
                        .render();
                let response = txn.run(&create).await?;
                let doc = gents_store::graphql::created_doc_id(&response, "InferenceCall")?;
                txn.add_resource_relationship(
                    "InferenceCall",
                    &doc,
                    "parent",
                    "sessions",
                    &session_doc,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .expect("persist one accounted inference call for the recovered request");
}

async fn snapshot(access: &ConfigAccess, session: &str) -> Value {
    let query = QuerySet::new()
        .plain(
            &Query::select(Selection::all().field(agent_request::DOC_ID))
                .filter(Filter::eq(agent_request::SESSION_ID, session))
                .order_by(agent_request::DOC_ID, Direction::Asc),
        )
        .plain(
            &Query::select(Selection::all().field(agent_tool_call::DOC_ID))
                .filter(Filter::eq(agent_tool_call::SESSION_ID, session))
                .order_by(agent_tool_call::DOC_ID, Direction::Asc),
        )
        .plain(
            &Query::select(Selection::all().field(agent_message::DOC_ID))
                .filter(Filter::eq(agent_message::SESSION_ID, session))
                .order_by(agent_message::DOC_ID, Direction::Asc),
        )
        .plain(
            &Query::select(Selection::all().field(agent_output_segment::DOC_ID))
                .filter(Filter::eq(agent_output_segment::SESSION_ID, session))
                .order_by(agent_output_segment::DOC_ID, Direction::Asc),
        )
        .plain(
            &Query::select(Selection::doc_id().field(agent_session::OBSERVATION))
                .filter(Filter::eq(agent_session::SESSION_ID, session)),
        )
        .plain(
            &Query::select(Selection::all().field(inference_call::DOC_ID))
                .filter(Filter::eq(inference_call::SESSION_ID, session))
                .order_by(inference_call::DOC_ID, Direction::Asc),
        )
        .render();
    access
        .transact_readonly("test.running_tool_recovery_snapshot", |txn| {
            let query = &query;
            Box::pin(async move { txn.run(query).await })
        })
        .await
        .expect("read recovery state as its Agent")["data"]
        .clone()
}

#[derive(Debug)]
enum RecoveryFault {
    Rollback,
    ParentReceipt,
    SweepReceipt(&'static str),
}

async fn exercise_running_tool_recovery(fault: RecoveryFault) {
    let (admission, lifecycle) = published_admission_with_owner(PublishedAdmissionOptions {
        name: format!("running-tool-recovery-{fault:?}"),
        await_mode: AwaitMode::Background,
        ..Default::default()
    })
    .await
    .expect("dispatch a canonically published background tool");
    let access = admission.tool.access().unwrap();
    let tool = admission.tool.doc_id().unwrap();
    let request = admission.tool.request_doc_id().unwrap();
    let session = admission.tool.session_id();
    seed_accounted_call(&access, lifecycle.request()).await;
    let observed = expire_observed_execution(&access, request).await;
    let now = chrono::Utc::now();
    let fresh_generation = "running-tool-recovery-generation";
    let observe = || snapshot(&access, session);
    let recover = || {
        recover_expired_generation_with_access_for_test(
            &access,
            &observed,
            observed.execution_generation.as_deref().unwrap(),
            observed.execution_lease_expires_at.as_deref().unwrap(),
            RecoveryFacts {
                fresh_generation: fresh_generation.into(),
                observed_now: now,
                selection_choice: None,
                expected_outcome: Some(RequestLifecycleState::Failed),
            },
        )
    };

    let before = observe().await;
    assert_eq!(before["AgentRequest"][0]["_docID"], request);
    assert_eq!(before["AgentRequest"][0]["lifecycle_state"], "processing");
    assert_eq!(before["AgentToolCall"][0]["_docID"], tool);
    assert_eq!(before["AgentToolCall"][0]["lifecycle_state"], "running");
    assert!(before["AgentToolCall"][0]["stuck_since"].is_null());
    assert_eq!(before["InferenceCall"].as_array().unwrap().len(), 1);
    assert_eq!(before["InferenceCall"][0]["prompt_tokens"], PROMPT_TOKENS);
    assert_eq!(
        before["InferenceCall"][0]["completion_tokens"],
        COMPLETION_TOKENS
    );

    let result = if matches!(fault, RecoveryFault::ParentReceipt) {
        let (result, fired) = ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
            Some("lifecycle.recover_expired_generation"),
            recover(),
        )
        .await;
        assert!(
            fired,
            "the transaction owner must lose the recovery receipt"
        );
        result.expect("recover the committed batch after receipt loss")
    } else if matches!(fault, RecoveryFault::SweepReceipt(_)) {
        recover().await.unwrap()
    } else {
        ConfigApplyTxn::assert_every_mutation_rolls_back(recover, observe)
            .await
            .0
    };
    assert_eq!(result, RecoveryResult::Won { published: 0 });
    let committed = observe().await;
    assert_eq!(
        committed["AgentOutputSegment"],
        before["AgentOutputSegment"]
    );
    assert_eq!(committed["AgentMessage"], before["AgentMessage"]);
    assert_eq!(committed["InferenceCall"], before["InferenceCall"]);
    assert_eq!(committed["AgentRequest"].as_array().unwrap().len(), 1);
    assert_eq!(committed["AgentRequest"][0]["_docID"], request);
    assert_eq!(committed["AgentRequest"][0]["lifecycle_state"], "failed");
    assert_eq!(
        committed["AgentRequest"][0]["execution_generation"],
        fresh_generation
    );
    assert_eq!(
        committed["AgentRequest"][0]["terminalized_at"],
        now.to_rfc3339()
    );
    let accepted = before["AgentMessage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["role"] == "assistant")
        .expect("recover the canonically published tool intent as the terminal output");
    let selected: TerminalOutput =
        serde_json::from_value(committed["AgentRequest"][0]["terminal_output"].clone()).unwrap();
    assert_eq!(
        selected,
        TerminalOutput::Message {
            message_doc_id: accepted["_docID"].as_str().unwrap().to_owned(),
        }
    );
    let mut accounted = before["AgentToolCall"].clone();
    let stuck_since = &committed["AgentToolCall"][0]["stuck_since"];
    let stuck_at = chrono::DateTime::parse_from_rfc3339(stuck_since.as_str().unwrap()).unwrap();
    assert_eq!(stuck_at.with_timezone(&chrono::Utc), now);
    accounted[0]["stuck_since"] = stuck_since.clone();
    assert_eq!(committed["AgentToolCall"], accounted);
    let latest = &committed["AgentSession"][0]["observation"]["latest_request"];
    assert_eq!(latest["request_doc_id"], request);
    assert_eq!(latest["lifecycle_state"], "failed");

    let identities = recovery_identities(&admission);
    let sweep =
        || ToolCallLifecycle::recover_all(&admission.node, &admission.node_did, &identities);
    let report = if let RecoveryFault::SweepReceipt(operation) = fault {
        let (result, fired) =
            ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(Some(operation), sweep())
                .await;
        assert!(fired, "missing receipt loss at {operation}");
        result.unwrap()
    } else {
        sweep().await.unwrap()
    };
    let reconcile = || {
        ToolCallLifecycle::reconcile_background_completion_side_effects(
            &admission.node,
            &admission.node_did,
            &identities,
        )
    };
    if matches!(
        fault,
        RecoveryFault::SweepReceipt("tool_call.fail_delivery")
    ) {
        assert_eq!(report.tool_calls_recovered, 0);
        assert_eq!(reconcile().await.unwrap().side_effects_converged, 1);
    } else {
        assert_eq!(report.tool_calls_recovered, 1);
    }
    let settled = observe().await;
    assert_eq!(settled["InferenceCall"], before["InferenceCall"]);
    assert_eq!(settled["AgentToolCall"].as_array().unwrap().len(), 1);
    assert_eq!(settled["AgentToolCall"][0]["_docID"], tool);
    assert_eq!(settled["AgentToolCall"][0]["lifecycle_state"], "failed");
    let obligations = || {
        completion_obligations(
            &access,
            session,
            &admission.node_did,
            admission.tool.requester_did(),
        )
    };
    let (notices, wakes) = obligations().await;
    assert_eq!(notices.len(), 1);
    assert_eq!(wakes.len(), 0);
    assert_eq!(
        settled["AgentToolCall"][0]["status"],
        gents_protocol::background_completion::CompletionDelivery::SettledWithoutWake {
            reason:
                gents_session::request::lifecycle::wake_eligibility::WakeSkipReason::ParentFailed
                    .settlement_reason(),
        }
        .render()
    );

    let (replay, mutations) =
        ConfigApplyTxn::with_successful_mutation_failure_at(None, recover()).await;
    assert_eq!(replay.unwrap(), result);
    assert_eq!(mutations, 0);
    assert_eq!(sweep().await.unwrap().tool_calls_recovered, 0);
    assert_eq!(reconcile().await.unwrap().side_effects_converged, 0);
    assert_eq!(obligations().await, (notices, wakes));
    assert_eq!(observe().await, settled);

    admission.node.shutdown().await.unwrap();
    std::fs::remove_dir_all(admission.path).unwrap();
}

#[nuclei::test]
async fn running_tool_recovery_rolls_back_at_every_mutation() {
    exercise_running_tool_recovery(RecoveryFault::Rollback).await;
}

#[nuclei::test]
async fn running_tool_recovery_receipt_loss_preserves_one_continuation() {
    exercise_running_tool_recovery(RecoveryFault::ParentReceipt).await;
}

#[nuclei::test]
async fn running_tool_recovery_settles_once_after_close_or_notice_receipt_loss() {
    for operation in [
        "tool_call.fail_delivery",
        "lifecycle.enqueue_background_completion",
    ] {
        exercise_running_tool_recovery(RecoveryFault::SweepReceipt(operation)).await;
    }
}
