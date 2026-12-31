use std::sync::Arc;

use gents_protocol::request_input::RequestInput;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use serde_json::json;

use super::super::*;
use super::{
    actor_context, create_actor_did, create_as, create_fresh_1_0_home, exec_as, grant_agent_nac,
    grant_read_nac, open_encrypted_node, stamp_legacy_lineage, TestResult,
};
use crate::graphql::created_doc_id;
use crate::identity::provision_agent_identity;
use crate::local::home;

#[nuclei::test]
async fn question_and_answer_migrate_with_remapped_ids_and_preserved_recipient_acp() -> TestResult {
    let fixture = create_fresh_1_0_home(96).await?;
    let participant = create_actor_did(&fixture.home, "participant").await?;
    let outsider = create_actor_did(&fixture.home, "outsider").await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let household_id = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    let nd = fixture.node.did();

    let src = open_encrypted_node(&fixture.data, &fixture.key, nd).await?;
    grant_agent_nac(&src, &fixture.owner, agent_did.as_str()).await?;
    grant_read_nac(&src, &fixture.owner, &participant).await?;
    grant_read_nac(&src, &fixture.owner, &outsider).await?;

    let old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "Home", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    let old_agent = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "{agent_did}", creation_nonce: "{}", node_did: "{nd}", display_name: "Asker", enabled: true }}) {{ _docID }} }}"#,
            agent_binding.creation_nonce
        ),
    )
    .await?;
    let acp = src.document_acp();
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("nodes", &old_node, ""),
        household_id,
        "agents",
        &old_agent,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        household_id,
        "agents",
        &old_agent,
        "executor",
        &[],
    )
    .await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("nodes", &old_node, "owner"),
        household_id,
        "agents",
        &old_agent,
        "administrator",
        &[],
    )
    .await?;

    let old_session = create_as(
        &src,
        &fixture.owner,
        "AgentSession",
        &format!(
            r#"mutation {{ create_AgentSession(input: {{ _agentID: "{old_agent}", session_id: "sess-q1", node_did: "{nd}", requester_did: "{}", agent_did: "{agent_did}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
            fixture.owner
        ),
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        household_id,
        "sessions",
        &old_session,
        "working_agent",
        &[],
    )
    .await?;

    let old_question = create_as(
        &src,
        &agent_did,
        "Question",
        &format!(
            r#"mutation {{ create_Question(input: {{
                question_key: "req-ask:question:deadbeef01",
                node_did: "{nd}",
                asker_did: "{agent_did}",
                addressee_did: "{participant}",
                status: "answered",
                title: "Deploy target",
                question: "{{\"prompt\":\"Ship?\",\"options\":[{{\"id\":\"yes\",\"label\":\"Yes\"}},{{\"id\":\"no\",\"label\":\"No\"}}]}}",
                session_id: "sess-q1",
                request_id: "req-ask",
                reply_agent_did: "{agent_did}",
                created_at: "2026-01-01T00:00:01Z",
                updated_at: "2026-01-01T00:00:02Z"
            }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    for recipient in [&fixture.owner, &participant] {
        acp.add_actor_relationship(
            &agent_did,
            recipient,
            household_id,
            "questions",
            &old_question,
            "recipient",
            &[],
        )
        .await?;
    }

    let req_query = defra_node::QueryRequest::new(
        "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
    )
    .with_identity(Some(fixture.owner.clone()))
    .with_context(actor_context(fixture.owner.as_str()))
    .with_variables(json!({
        "input": {
            "_filed_underID": old_session,
            "request_id": "req-reply-1",
            "purpose": "chat",
            "node_did": nd,
            "requester_did": fixture.owner.as_str(),
            "agent_did": agent_did.as_str(),
            "session_id": "sess-q1",
            "session_doc_id": old_session,
            "agent_doc_id": old_agent,
            "retry_key": "rk-q1",
            "content": "Decision on Deploy target: Yes (yes)",
            "input": {
                "question_reply": {
                    "source_doc_id": old_question,
                    "question_hash": "h123",
                    "answer": { "option_ids": ["yes"] }
                }
            },
            "lifecycle_state": "completed",
            "caused_by_source_doc_id": old_question,
            "created_at": "2026-01-01T00:00:02Z"
        }
    }));
    let req_create = src.execute_request(req_query).await;
    assert!(
        !req_create.has_errors(),
        "seed AgentRequest: {:?}",
        req_create.errors
    );
    let old_request = created_doc_id(&json!({ "data": req_create.data }), "AgentRequest")?;

    let old_answer = create_as(
        &src,
        &agent_did,
        "QuestionAnswer",
        &format!(
            r#"mutation {{ create_QuestionAnswer(input: {{
                _questionID: "{old_question}",
                question_doc_id: "{old_question}",
                answerer_did: "{participant}",
                answer: "{{\"option_ids\":[\"yes\"]}}",
                question_hash: "h123",
                reply_request_doc_id: "{old_request}",
                created_at: "2026-01-01T00:00:03Z"
            }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    for recipient in [&fixture.owner, &participant] {
        acp.add_actor_relationship(
            &agent_did,
            recipient,
            household_id,
            "question_answers",
            &old_answer,
            "recipient",
            &[],
        )
        .await?;
    }

    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    stamp_legacy_lineage(&fixture.data, &fixture.key, 6, 3, false).await?;

    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let report =
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await?
            .expect("migration report");
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, nd).await?;
    let q_resp = exec_as(
        &promoted,
        &participant,
        "{ Question { _docID question_key status } }",
    )
    .await?;
    let q_rows = gents_protocol::graphql::graphql_rows_from_response(&q_resp, "Question");
    assert_eq!(q_rows.len(), 1);
    let new_question = q_rows[0]["_docID"].as_str().unwrap().to_owned();
    assert_ne!(new_question, old_question);
    assert_eq!(q_rows[0]["status"], json!("answered"));

    let req_resp = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentRequest { _docID caused_by_source_doc_id input } }",
    )
    .await?;
    let req_rows = gents_protocol::graphql::graphql_rows_from_response(&req_resp, "AgentRequest");
    assert_eq!(req_rows.len(), 1);
    let new_request = req_rows[0]["_docID"].as_str().unwrap().to_owned();
    assert_eq!(req_rows[0]["caused_by_source_doc_id"], json!(new_question));
    let decoded_input: RequestInput = serde_json::from_value(req_rows[0]["input"].clone())?;
    assert_eq!(
        decoded_input
            .question_reply
            .as_ref()
            .map(|r| r.source_doc_id.as_str()),
        Some(new_question.as_str())
    );

    let ans_resp = exec_as(
        &promoted,
        &participant,
        "{ QuestionAnswer { _docID _questionID question_doc_id reply_request_doc_id answerer_did } }",
    )
    .await?;
    let ans_rows = gents_protocol::graphql::graphql_rows_from_response(&ans_resp, "QuestionAnswer");
    assert_eq!(ans_rows.len(), 1);
    assert_eq!(ans_rows[0]["_questionID"], json!(new_question));
    assert_eq!(ans_rows[0]["question_doc_id"], json!(new_question));
    assert_eq!(ans_rows[0]["reply_request_doc_id"], json!(new_request));
    assert_eq!(ans_rows[0]["answerer_did"], json!(participant.as_str()));

    let owner_ans = exec_as(&promoted, &fixture.owner, "{ QuestionAnswer { _docID } }").await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&owner_ans, "QuestionAnswer").len(),
        1
    );

    grant_read_nac(&promoted, &fixture.owner, &outsider).await?;
    let outsider_q = exec_as(&promoted, &outsider, "{ Question { _docID } }").await?;
    assert!(
        gents_protocol::graphql::graphql_rows_from_response(&outsider_q, "Question").is_empty()
    );
    let outsider_a = exec_as(&promoted, &outsider, "{ QuestionAnswer { _docID } }").await?;
    assert!(
        gents_protocol::graphql::graphql_rows_from_response(&outsider_a, "QuestionAnswer")
            .is_empty()
    );

    let p_acp = promoted.document_acp();
    assert!(
        p_acp
            .check_named_permission(
                &participant,
                "answer",
                household_id,
                "questions",
                &new_question
            )
            .await?
    );
    assert!(
        !p_acp
            .check_named_permission(
                &participant,
                "update",
                household_id,
                "questions",
                &new_question
            )
            .await?
    );
    assert!(
        p_acp
            .check_named_permission(
                &agent_did,
                "update",
                household_id,
                "questions",
                &new_question
            )
            .await?
    );

    drop(p_acp);
    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}
