use super::ReplayAssociations;
use crate::session::provider_context_reduction::{
    load_for_request, persist, reduction_key, rendered_capture_cites_reduction, request_scope,
    resolve_prior_reduction_keys, NewProviderContextReduction,
};
use defra_node::Node as EmbeddedNode;
use gents_inference::llm::message::{
    AssistantContent, Message, Text, ToolCall, ToolFunction, ToolResult, ToolResultContent,
    UserContent,
};
use gents_protocol::rendered_request::{AssemblyBuildPath, AssemblyTrace, ProvenanceManifest};
use gents_protocol::transcript::SourceBoundary;
use serde_json::Value;

fn unassociated(prefix: &[Message], suffix: &[Message]) -> ReplayAssociations {
    let tagged = |messages: &[Message]| {
        messages
            .iter()
            .cloned()
            .map(gents_loop::loop_stream::TaggedMessage::unassociated)
            .collect::<Vec<_>>()
    };
    ReplayAssociations::from_tagged_split(vec![], &tagged(prefix), &tagged(suffix), &[])
}

fn checkpoint(value: u64) -> Vec<Message> {
    vec![Message::user(format!("checkpoint:{value}"))]
}

fn boundary(request_doc_id: &str, claim_commit: u64) -> SourceBoundary {
    SourceBoundary {
        boundary_version: 2,
        request_doc_id: request_doc_id.to_string(),
        request_commit_cid: format!("claim-cid-{claim_commit}"),
        canonical_through: None,
    }
}

fn open_pair_projection() -> (Vec<Message>, Vec<Message>) {
    let call = Message::Assistant {
        request_id: None,
        id: None,
        content: vec![AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: "call-1".to_string(),
            call_id: Some("call-1".to_string()),
            function: ToolFunction {
                name: "read".to_string(),
                arguments: Value::Object(Default::default()),
            },
            signature: None,
            additional_params: None,
        })],
    };
    let result = Message::User {
        content: vec![UserContent::ToolResult(ToolResult {
            id: "call-1".to_string(),
            call_id: Some("call-1".to_string()),
            content: vec![ToolResultContent::Text(Text {
                text: "done".to_string(),
            })],
        })],
    };
    (vec![call], vec![result])
}

fn provenance(scope: &str, messages: Vec<Message>, keys: Vec<String>) -> String {
    serde_json::to_string(&ProvenanceManifest::captured_only(
        scope.to_string(),
        None,
        None,
        AssemblyTrace::from_effective_messages(AssemblyBuildPath::Budgeted, messages)
            .with_reduction_keys(keys),
    ))
    .unwrap()
}

struct ReductionTestEnv {
    _directory: tempfile::TempDir,
    node: std::sync::Arc<EmbeddedNode>,
    node_did: String,
    agent_did: String,
    signer: gents_store::identity::ManagedAgentSigner,
    access: gents_store::config_client::ConfigAccess,
}

async fn setup_reduction_env(session_id: &str) -> ReductionTestEnv {
    use gents_store::identity::NodeIdentity as _;
    let directory = tempfile::tempdir().unwrap();
    let identity =
        gents_store::identity::KeyIdentity::load_or_create(directory.path().join("node.key"), None)
            .unwrap();
    let node_did = identity.did().to_owned();
    let node = std::sync::Arc::new(
        EmbeddedNode::builder()
            .with_node_identity_did(&node_did)
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    let binding = gents_store::identity::provision_agent_identity(&identity).unwrap();
    let agent = gents_store::identity::resolve_agent_identity(&identity, &binding).unwrap();
    let agent_did = agent.did().to_owned();
    let signer = agent.managed_agent_signer().unwrap();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent_did.parse().unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    access
        .transact_write("test.reduction.session", |txn| {
            let (node_did, agent_did) = (&node_did, &agent_did);
            Box::pin(async move {
                let input = gents_store::test_support::filed_input_in_txn(
                    txn,
                    "AgentSession",
                    serde_json::json!({
                        "session_id": session_id, "node_did": node_did, "agent_did": agent_did,
                        "created_at": "2026-01-01T00:00:00Z",
                    }),
                )
                .await;
                txn.execute_with_variables(
                    "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                    &serde_json::json!({ "input": input }),
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    ReductionTestEnv {
        _directory: directory,
        node,
        node_did,
        agent_did,
        signer,
        access,
    }
}

#[nuclei::test]
async fn generated_durable_reduction_cases_pin_storage_and_capture_citations() {
    for case in gents_lean_vocab::families::contract_cases_durable_reduction::cases() {
        let name = case.input.name.clone();
        let turn_index = usize::try_from(case.input.turn_index).unwrap();
        let ordinal = usize::try_from(case.input.ordinal).unwrap();
        let ReductionTestEnv {
            _directory,
            node,
            node_did,
            agent_did,
            signer,
            access,
        } = setup_reduction_env("session-11").await;
        let request_doc_id = format!("request-doc-{}", case.input.request_doc_id);
        let key = reduction_key(
            &node_did,
            "session-11",
            &request_doc_id,
            turn_index,
            ordinal,
        )
        .unwrap();

        let mut parent_key = None;
        if ordinal > 1 {
            assert_eq!(ordinal, 2, "test fixture only models one predecessor");
            let predecessor_claim = case.input.claim_commit.saturating_sub(1);
            let predecessor_boundary = boundary(&request_doc_id, predecessor_claim);
            let predecessor_checkpoint = checkpoint(case.input.checkpoint.saturating_sub(1));
            let predecessor_associations =
                unassociated(&[Message::user("older")], &predecessor_checkpoint);
            let predecessor = persist(
                &node,
                &signer,
                NewProviderContextReduction {
                    agent_did: &agent_did,
                    node_did: &node_did,
                    requester_did: None,
                    session_id: "session-11",
                    request_id: "request-11",
                    request_doc_id: &request_doc_id,
                    request_commit_cid: &format!("claim-cid-{predecessor_claim}"),
                    reduction_index: 1,
                    turn_index: turn_index.saturating_sub(1),
                    parent_reduction_key: None,
                    producer_call: None,
                    source_boundary: &predecessor_boundary,
                    compacted_prefix: &[Message::user("older")],
                    retained_suffix: &predecessor_checkpoint,
                    kept_messages: &[],
                    checkpoint_messages: &predecessor_checkpoint,
                    replay_associations: &predecessor_associations,
                    summary: "",
                    original_tokens: 120,
                    compacted_tokens: 30,
                },
            )
            .await
            .unwrap();
            parent_key = Some(predecessor.reduction_key);
        }

        let mut prior_doc_id = None;
        if let Some(prior_checkpoint) = case.input.prior_checkpoint {
            let prior_claim = case
                .input
                .prior_claim_commit
                .unwrap_or(case.input.claim_commit);
            let prior_messages = checkpoint(prior_checkpoint);
            let prior_boundary = boundary(&request_doc_id, prior_claim);
            let prior_associations = unassociated(&[Message::user("old")], &prior_messages);
            let row = persist(
                &node,
                &signer,
                NewProviderContextReduction {
                    agent_did: &agent_did,
                    node_did: &node_did,
                    requester_did: None,
                    session_id: "session-11",
                    request_id: "request-11",
                    request_doc_id: &request_doc_id,
                    request_commit_cid: &format!("claim-cid-{prior_claim}"),
                    reduction_index: ordinal,
                    turn_index,
                    parent_reduction_key: None,
                    producer_call: None,
                    source_boundary: &prior_boundary,
                    compacted_prefix: &[Message::user("old")],
                    retained_suffix: &prior_messages,
                    kept_messages: &[],
                    checkpoint_messages: &prior_messages,
                    replay_associations: &prior_associations,
                    summary: "",
                    original_tokens: 100,
                    compacted_tokens: 20,
                },
            )
            .await
            .unwrap();
            prior_doc_id = Some(row.doc_id);
        }

        let intended_checkpoint = checkpoint(case.input.checkpoint);
        let (prefix, suffix) = if case.input.pair_closed {
            (vec![Message::user("old")], intended_checkpoint.clone())
        } else {
            open_pair_projection()
        };
        let intended_checkpoint = if case.input.pair_closed {
            intended_checkpoint
        } else {
            suffix.clone()
        };
        let intended_boundary = boundary(&request_doc_id, case.input.claim_commit);
        let request_commit_cid = format!("claim-cid-{}", case.input.claim_commit);
        let associations = unassociated(&prefix, &suffix);
        let result = persist(
            &node,
            &signer,
            NewProviderContextReduction {
                agent_did: &agent_did,
                node_did: &node_did,
                requester_did: None,
                session_id: "session-11",
                request_id: "request-11",
                request_doc_id: &request_doc_id,
                request_commit_cid: &request_commit_cid,
                reduction_index: ordinal,
                turn_index,
                parent_reduction_key: parent_key.as_deref(),
                producer_call: None,
                source_boundary: &intended_boundary,
                compacted_prefix: &prefix,
                retained_suffix: &suffix,
                kept_messages: &[],
                checkpoint_messages: &intended_checkpoint,
                replay_associations: &associations,
                summary: "",
                original_tokens: 100,
                compacted_tokens: 20,
            },
        )
        .await;

        let outcome = match &result {
            Ok(row) if prior_doc_id.as_deref() == Some(row.doc_id.as_str()) => "idempotent",
            Ok(_) => "fresh",
            Err(error) if error.to_string().contains("open tool-call/result pair") => "pair_open",
            Err(error) if error.to_string().contains("conflicting immutable facts") => "conflict",
            Err(error) => panic!("{name}: persist failed outside its modeled refusals: {error:#}"),
        };

        let loaded = load_for_request(
            &access,
            request_scope(&node_did, "session-11", &request_doc_id),
        )
        .await
        .unwrap();
        let durable_after = loaded.iter().any(|row| {
            row.reduction_key == key
                && row.request_commit_cid == request_commit_cid
                && row.checkpoint_messages().unwrap() == intended_checkpoint
        });
        if !case.input.pair_closed {
            assert!(
                !loaded.iter().any(|row| row.reduction_key == key),
                "{name}: recovery may only restore projections from a pair-closed store"
            );
        }

        let cited_keys = |cites: bool| if cites { vec![key.clone()] } else { Vec::new() };
        let inference_provenance = if case.input.inference_supported {
            provenance(
                "inference.1",
                intended_checkpoint.clone(),
                cited_keys(case.input.inference_cites),
            )
        } else {
            serde_json::json!({"manifest_version": 999}).to_string()
        };
        let inference = rendered_capture_cites_reduction(
            "inference.1",
            i64::try_from(turn_index).unwrap(),
            &inference_provenance,
            i64::try_from(turn_index).unwrap(),
            &key,
        );
        let title = rendered_capture_cites_reduction(
            "title.1",
            i64::try_from(turn_index).unwrap(),
            &provenance(
                "title.1",
                intended_checkpoint,
                cited_keys(case.input.title_cites),
            ),
            i64::try_from(turn_index).unwrap(),
            &key,
        );
        case.check(
            gents_lean_vocab::families::contract_cases_durable_reduction::DurableReductionOutput {
                outcome: outcome.to_owned(),
                durable_after,
                consumed: inference || title,
            },
        );
        node.shutdown().await.expect("node shutdown");
    }

    assert!(!rendered_capture_cites_reduction(
        "malformed-scope",
        0,
        "{not-json",
        0,
        "reduction-key",
    ));
    assert!(!rendered_capture_cites_reduction(
        "inference.1",
        0,
        "{not-json",
        0,
        "reduction-key",
    ));
}

#[nuclei::test]
async fn resolve_prior_reduction_keys_adopts_landed_uncertain_row_and_preserves_chain() {
    let ReductionTestEnv {
        _directory,
        node,
        node_did,
        agent_did,
        signer,
        access,
    } = setup_reduction_env("session-adopt").await;

    let request_doc_id = "request-doc-adopt";
    let first_boundary = boundary(request_doc_id, 1);
    let first_checkpoint = checkpoint(1);
    let first_associations = unassociated(&[Message::user("first")], &first_checkpoint);
    let landed = persist(
        &node,
        &signer,
        NewProviderContextReduction {
            agent_did: &agent_did,
            node_did: &node_did,
            requester_did: None,
            session_id: "session-adopt",
            request_id: "request-adopt",
            request_doc_id,
            request_commit_cid: "claim-cid-1",
            reduction_index: 1,
            turn_index: 1,
            parent_reduction_key: None,
            producer_call: None,
            source_boundary: &first_boundary,
            compacted_prefix: &[Message::user("first")],
            retained_suffix: &first_checkpoint,
            kept_messages: &[],
            checkpoint_messages: &first_checkpoint,
            replay_associations: &first_associations,
            summary: "",
            original_tokens: 100,
            compacted_tokens: 20,
        },
    )
    .await
    .unwrap();

    let unlanded_key = reduction_key(&node_did, "session-adopt", request_doc_id, 2, 1).unwrap();
    let (effective_prior, adopted) = resolve_prior_reduction_keys(
        &access,
        &node_did,
        "session-adopt",
        &[],
        &[landed.reduction_key.clone(), unlanded_key],
    )
    .await
    .unwrap();
    assert_eq!(effective_prior, vec![landed.reduction_key.clone()]);
    assert_eq!(adopted, vec![landed.reduction_key.clone()]);

    let second_boundary = boundary(request_doc_id, 2);
    let second_checkpoint = checkpoint(2);
    let second_associations = unassociated(&[Message::user("second")], &second_checkpoint);
    let second = persist(
        &node,
        &signer,
        NewProviderContextReduction {
            agent_did: &agent_did,
            node_did: &node_did,
            requester_did: None,
            session_id: "session-adopt",
            request_id: "request-adopt",
            request_doc_id,
            request_commit_cid: "claim-cid-2",
            reduction_index: effective_prior.len() + 1,
            turn_index: 3,
            parent_reduction_key: effective_prior.last().map(String::as_str),
            producer_call: None,
            source_boundary: &second_boundary,
            compacted_prefix: &[Message::user("second")],
            retained_suffix: &second_checkpoint,
            kept_messages: &[],
            checkpoint_messages: &second_checkpoint,
            replay_associations: &second_associations,
            summary: "",
            original_tokens: 120,
            compacted_tokens: 25,
        },
    )
    .await
    .unwrap();
    assert_eq!(second.reduction_index, 2);
    assert_eq!(
        second.parent_reduction_key.as_deref(),
        Some(landed.reduction_key.as_str())
    );

    let chain = load_for_request(
        &access,
        request_scope(&node_did, "session-adopt", request_doc_id),
    )
    .await
    .expect("adopted reduction chain must pass validate_chain");
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].reduction_key, landed.reduction_key);
    assert_eq!(chain[1].reduction_key, second.reduction_key);
    node.shutdown().await.expect("node shutdown");
}
