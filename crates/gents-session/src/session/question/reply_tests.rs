use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use defra_node::Node as EmbeddedNode;
use gents_protocol::question::{Question, QuestionReply, QuestionResponse};
use gents_protocol::row::{AgentRequest, QuestionAnswerRow, QuestionRow};
use gents_protocol::schemas::{QUESTION_ANSWER_NAME, QUESTION_NAME};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::{escape_graphql_string, rows, single_mutation_document};
use gents_store::identity::{KeyIdentity, NodeIdentity as _};
use gents_store::node_scope::ContextCalls as _;
use gents_store::test_support::{fixture_agent, fixture_root};
use serde_json::json;

use super::reply::{
    check_submit, claim_reply_in_txn, question_hash, Refusal, ReplyRoute, SubmitCheck,
};
use super::tests::{agent_access, test_node, AGENT_NONCE};

const SESSION: &str = "session-1";

fn question_text() -> String {
    json!({
        "prompt": "Which plan?",
        "options": [{"id": "small", "label": "Small"}, {"id": "large", "label": "Large"}]
    })
    .to_string()
}

fn small() -> QuestionResponse {
    QuestionResponse {
        option_ids: vec!["small".into()],
        ..Default::default()
    }
}

async fn person(node: &EmbeddedNode) -> KeyIdentity {
    let identity = KeyIdentity::generate().unwrap();
    admit(node, identity.did()).await;
    identity
}

async fn admit(node: &EmbeddedNode, did: &str) {
    let context =
        defra_core::RequestContext::default().with_identity(Some(fixture_root().did().to_owned()));
    for permission in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
        acp::nac::NodePermission::DocumentUpdate,
    ] {
        node.add_nac_actor_relationship_as(&context, permission.as_str(), did)
            .await
            .unwrap();
    }
}

struct Filed<'a> {
    asker: Option<&'a str>,
    session_id: &'a str,
    reply_agent_did: &'a str,
    status: &'a str,
    recipients: &'a [&'a str],
}

async fn file(node: &Arc<EmbeddedNode>, filed: Filed<'_>) -> QuestionRow {
    let now = Utc::now().to_rfc3339();
    let mutation = {
        use gents_protocol::document_query::{fields::question as fields, Create, Input};
        Create::new(
            Input::new()
                .set(fields::QUESTION_KEY, uuid::Uuid::new_v4().to_string())
                .set(fields::NODE_DID, fixture_root().did())
                .set(
                    fields::ASKER_DID,
                    filed
                        .asker
                        .map(str::to_owned)
                        .unwrap_or_else(|| fixture_agent(AGENT_NONCE).did().to_owned()),
                )
                .set(
                    fields::ADDRESSEE_DID,
                    filed.recipients.first().copied().unwrap_or(""),
                )
                .set(fields::STATUS, filed.status)
                .set(fields::TITLE, "Plan")
                .set(fields::QUESTION, question_text())
                .set(fields::SESSION_ID, filed.session_id)
                .set(fields::REQUEST_ID, "asking")
                .set(fields::REPLY_AGENT_DID, filed.reply_agent_did)
                .set(fields::CREATED_AT, &now)
                .set(fields::UPDATED_AT, &now),
        )
        .returning(gents_protocol::document_query::Selection::doc_id())
        .render()
    };
    let recipients: Vec<identity::Did> = filed
        .recipients
        .iter()
        .map(|did| identity::Did::new(*did).unwrap())
        .collect();
    let doc = agent_access(node)
        .transact_write("test.question.file", |txn| {
            let mutation = &mutation;
            let recipients = &recipients;
            Box::pin(async move {
                let value = txn.run(mutation).await?;
                let doc = gents_store::graphql::created_doc_id(&value, QUESTION_NAME)?;
                for recipient in recipients {
                    txn.add_actor_relationship(QUESTION_NAME, &doc, "recipient", recipient)
                        .await?;
                }
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap();
    load(node, &doc).await
}

async fn load(node: &Arc<EmbeddedNode>, doc: &str) -> QuestionRow {
    let query = {
        use gents_protocol::document_query::{
            fields::question as fields, Filter, Query, Selection,
        };
        Query::select(Selection::all().field(fields::DOC_ID))
            .filter(Filter::eq(fields::DOC_ID, doc))
            .render()
    };
    let response = agent_access(node).read(&query).await.unwrap();
    serde_json::from_value::<Vec<QuestionRow>>(response["data"][QUESTION_NAME].clone())
        .unwrap()
        .remove(0)
}

async fn answers_as(access: &ConfigAccess, question: &str) -> Vec<QuestionAnswerRow> {
    let query = {
        use gents_protocol::document_query::{
            fields::question_answer as fields, Filter, Query, Selection,
        };
        Query::select(Selection::all().field(fields::DOC_ID))
            .filter(Filter::eq(fields::QUESTION_DOC_ID, question))
            .render()
    };
    let response = access.read(&query).await.unwrap();
    serde_json::from_value(response["data"][QUESTION_ANSWER_NAME].clone()).unwrap()
}

fn reply_to(question: &QuestionRow, response: &QuestionResponse) -> QuestionReply {
    QuestionReply {
        source_doc_id: question.doc_id.clone(),
        question_hash: question_hash(&question.question),
        answer: response.clone(),
    }
}

fn rendered(question: &QuestionRow, response: &QuestionResponse) -> String {
    Question::from_payload(&question.question)
        .unwrap()
        .reply_content(&question.title, response)
        .unwrap()
}

struct Sent<'a> {
    source: Option<&'a str>,
    origin: &'a str,
    content: String,
    reply: Option<QuestionReply>,
    tamper: bool,
}

async fn signed(
    node: &EmbeddedNode,
    signer: &dyn gents_store::identity::NodeIdentity,
    id: &str,
    sent: Sent<'_>,
) -> AgentRequest {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    };
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        id,
        RequestScope::new(
            fixture_root().did(),
            signer.did(),
            fixture_agent(AGENT_NONCE).did(),
            SESSION,
        ),
        &sent.content,
        sent.origin,
        Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        AgentRequestAdmissionRecord::local_self(signer.did()),
    );
    create.caused_by_source_doc_id = sent.source.map(str::to_owned);
    create.input.question_reply = sent.reply;
    crate::request::admission::sign_agent_request_create(signer, &mut create)
        .await
        .unwrap();
    if sent.tamper {
        create.content = format!("{} (changed after signing)", create.content);
    }
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(node, &create.graphql_mutation().unwrap()).await,
        )
        .await;
    let doc = single_mutation_document(&response, "create_AgentRequest")
        .unwrap()
        .unwrap();
    let doc_id = doc["_docID"].as_str().unwrap();
    node.add_dac_actor_relationship_by(
        fixture_root().did(),
        "AgentRequest",
        doc_id,
        "working_agent",
        fixture_agent(AGENT_NONCE).did(),
    )
    .await
    .unwrap();
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
        escape_graphql_string(doc_id),
        gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
    );
    let record =
        rows::<gents_protocol::row::AgentRequestRow>(&node.execute(&query).await, "AgentRequest")
            .unwrap()
            .remove(0);
    AgentRequest::try_from(record).unwrap()
}

async fn claim(node: &Arc<EmbeddedNode>, request: &AgentRequest) -> Result<()> {
    agent_access(node)
        .transact_write("test.question.claim", |txn| {
            Box::pin(async move {
                let mutation = format!(
                    r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ lifecycle_state: "claimed" }}) {{ _docID }} }}"#,
                    escape_graphql_string(&request.doc_id)
                );
                txn.execute_local_response(&mutation).await?;
                claim_reply_in_txn(txn, request, &Utc::now().to_rfc3339()).await
            })
        })
        .await
}

fn access_of(node: &Arc<EmbeddedNode>, did: &str) -> ConfigAccess {
    ConfigAccess::local_as(node.clone(), identity::Did::new(did).unwrap())
}

#[nuclei::test]
async fn a_reply_is_claimed_as_the_model_says() {
    use gents_lean_vocab::families::question_reply_contracts_claim as family;
    let node = test_node().await;
    let signer = person(&node).await;
    let partner = person(&node).await;
    let outsider = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    for (index, case) in family::cases().iter().enumerate() {
        let input = &case.input;
        let mut recipients = vec![partner.did()];
        if input.signer_may_answer {
            recipients.push(signer.did());
        }
        let status = match input.held.as_str() {
            "open" => "open",
            "withdrawn" => "withdrawn",
            _ => "answered",
        };
        let question = file(
            &node,
            Filed {
                asker: None,
                session_id: if input.same_session {
                    SESSION
                } else {
                    "elsewhere"
                },
                reply_agent_did: if input.same_agent {
                    &agent
                } else {
                    "did:key:someone"
                },
                status,
                recipients: &recipients,
            },
        )
        .await;
        let source = match input.source.as_str() {
            "none" => None,
            "other" => Some("bae-00000000-0000-0000-0000-000000000000"),
            _ => Some(question.doc_id.as_str()),
        };
        let response = small();
        let content = if input.accepted {
            rendered(&question, &response)
        } else {
            "Large, please".to_owned()
        };
        let agent_key = fixture_agent(AGENT_NONCE);
        let reply_signer: &dyn gents_store::identity::NodeIdentity = if input.signer_is_asker {
            agent_key.as_ref()
        } else {
            &signer
        };
        let request = signed(
            &node,
            reply_signer,
            &format!("reply-{index}"),
            Sent {
                source,
                origin: if input.interactive {
                    "interactive"
                } else {
                    "scheduled"
                },
                content,
                reply: Some(reply_to(&question, &response)),
                tamper: !input.authenticated,
            },
        )
        .await;
        let held_by = match input.held.as_str() {
            "answered_here" => Some(request.doc_id.clone()),
            "answered_elsewhere" => Some("earlier".to_owned()),
            _ => None,
        };
        if let Some(reply_doc) = held_by {
            let mutation = {
                use gents_protocol::document_query::{
                    fields::question_answer as fields, Create, Input, Selection,
                };
                Create::new(
                    Input::new()
                        .set(fields::QUESTION_ID, &question.doc_id)
                        .set(fields::QUESTION_DOC_ID, &question.doc_id)
                        .set(fields::ANSWERER_DID, reply_signer.did())
                        .set(fields::ANSWER, "{}")
                        .set(fields::QUESTION_HASH, question_hash(&question.question))
                        .set(fields::REPLY_REQUEST_DOC_ID, &reply_doc)
                        .set(fields::CREATED_AT, Utc::now().to_rfc3339()),
                )
                .returning(Selection::doc_id())
                .render()
            };
            agent_access(&node)
                .transact_write("test.question.held", |txn| {
                    let mutation = &mutation;
                    Box::pin(async move {
                        txn.run(mutation).await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
                .unwrap();
        }
        let before = answers_as(&agent_access(&node), &question.doc_id)
            .await
            .len();
        let admitted = claim(&node, &request).await;
        if let Err(error) = &admitted {
            assert!(
                crate::request::lifecycle::is_claim_admission_error(error),
                "{:?}: {error:#}",
                case.input
            );
        }
        let answers = answers_as(&agent_access(&node), &question.doc_id).await;
        let creates = answers.len() > before;
        if creates {
            assert_eq!(load(&node, &question.doc_id).await.status, "answered");
        }
        let reads = |did: &str| {
            let access = access_of(&node, did);
            let doc = question.doc_id.clone();
            async move { creates && answers_as(&access, &doc).await.len() == 1 }
        };
        let recipients_read = reads(signer.did()).await && reads(partner.did()).await;
        let outsider_reads = reads(outsider.did()).await;
        case.check(family::ClaimOutput {
            admitted: admitted.is_ok(),
            creates,
            recipients_read,
            outsider_reads,
        });
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn the_asker_is_refused_as_the_answerer_of_its_own_question() {
    let node = test_node().await;
    let asker = fixture_agent(AGENT_NONCE);
    let agent = asker.did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[asker.did()],
        },
    )
    .await;
    let response = small();
    let request = signed(
        &node,
        asker.as_ref(),
        "self-reply",
        Sent {
            source: Some(&question.doc_id),
            origin: "interactive",
            content: rendered(&question, &response),
            reply: Some(reply_to(&question, &response)),
            tamper: false,
        },
    )
    .await;
    let refused = claim(&node, &request).await.unwrap_err();
    assert!(
        matches!(
            refused.downcast_ref::<crate::request::lifecycle::ClaimAdmissionError>(),
            Some(crate::request::lifecycle::ClaimAdmissionError::Refused { owner: "question", subject, reason })
                if subject == &question.doc_id && reason == Refusal::Asker.describe()
        ),
        "{refused:#}"
    );
    assert_eq!(load(&node, &question.doc_id).await.status, "open");
    assert!(answers_as(&agent_access(&node), &question.doc_id)
        .await
        .is_empty());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn submit_refuses_a_closed_question_another_route_and_a_reply_that_does_not_fit() {
    let node = test_node().await;
    let addressee = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let filed = |status: &'static str| {
        let node = &node;
        let agent = &agent;
        let recipient = addressee.did();
        async move {
            file(
                node,
                Filed {
                    asker: None,
                    session_id: SESSION,
                    reply_agent_did: agent,
                    status,
                    recipients: &[recipient],
                },
            )
            .await
        }
    };
    let open = filed("open").await;
    let response = small();
    let root = fixture_root();
    let check = |question: QuestionRow, session_id: &'static str, content: Option<&'static str>| {
        let signer = access_of(&node, addressee.did());
        let input = gents_protocol::request_input::RequestInput {
            question_reply: Some(reply_to(&question, &response)),
            ..Default::default()
        };
        let content = content.map_or_else(|| rendered(&question, &response), str::to_owned);
        let route = ReplyRoute {
            node_did: root.did(),
            agent_did: &agent,
            session_id,
        };
        async move {
            check_submit(&signer, &question.doc_id, route, &input, &content)
                .await
                .unwrap()
        }
    };
    let refused = |refusal: Refusal| SubmitCheck::Refused(refusal.describe().to_owned());
    for status in ["answered", "withdrawn"] {
        assert_eq!(
            check(filed(status).await, SESSION, None).await,
            refused(Refusal::Closed),
            "{status}"
        );
    }
    assert_eq!(
        check(open.clone(), "elsewhere", None).await,
        refused(Refusal::Unrouted)
    );
    assert_eq!(
        check(open.clone(), SESSION, Some("Large, please")).await,
        refused(Refusal::NotAccepted)
    );
    assert_eq!(check(open, SESSION, None).await, SubmitCheck::Admitted);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn a_trigger_run_question_is_answerable_by_its_addressee() {
    let node = test_node().await;
    let addressee = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: None,
            session_id: "trigger-session",
            reply_agent_did: &agent,
            status: "open",
            recipients: &[addressee.did()],
        },
    )
    .await;
    let response = small();
    let input = gents_protocol::request_input::RequestInput {
        question_reply: Some(reply_to(&question, &response)),
        ..Default::default()
    };
    let check = check_submit(
        &access_of(&node, addressee.did()),
        &question.doc_id,
        ReplyRoute {
            node_did: fixture_root().did(),
            agent_did: &agent,
            session_id: "trigger-session",
        },
        &input,
        &rendered(&question, &response),
    )
    .await
    .unwrap();
    assert_eq!(check, SubmitCheck::Admitted);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn a_signer_who_may_not_answer_finds_no_question_at_submit() {
    let node = test_node().await;
    let addressee = person(&node).await;
    let outsider = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[addressee.did()],
        },
    )
    .await;
    let response = small();
    let input = gents_protocol::request_input::RequestInput {
        question_reply: Some(reply_to(&question, &response)),
        ..Default::default()
    };
    let root = fixture_root();
    let route = || ReplyRoute {
        node_did: root.did(),
        agent_did: &agent,
        session_id: SESSION,
    };
    let content = rendered(&question, &response);
    for signer in [root.did(), outsider.did()] {
        assert_eq!(
            check_submit(
                &access_of(&node, signer),
                &question.doc_id,
                route(),
                &input,
                &content
            )
            .await
            .unwrap(),
            SubmitCheck::NotAQuestion,
            "{signer}"
        );
    }
    assert_eq!(
        check_submit(
            &access_of(&node, addressee.did()),
            &question.doc_id,
            route(),
            &input,
            &content
        )
        .await
        .unwrap(),
        SubmitCheck::Admitted
    );
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn only_the_asker_writes_a_question_status() {
    let node = test_node().await;
    let addressee = fixture_agent(&"d".repeat(64));
    admit(&node, addressee.did()).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[addressee.did()],
        },
    )
    .await;
    let mark = |status: &'static str| {
        use gents_protocol::document_query::{fields::question as fields, Filter, Input, Update};
        Update::matching(
            Filter::eq(fields::DOC_ID, &question.doc_id),
            Input::new().set(fields::STATUS, status),
        )
        .render()
    };
    let write = |access: ConfigAccess, mutation| async move {
        access
            .transact_write("test.question.status", |txn| {
                let mutation = &mutation;
                Box::pin(async move {
                    let response = txn.run_local_response(mutation).await?;
                    Ok::<_, anyhow::Error>(
                        single_mutation_document(&response, &format!("update_{QUESTION_NAME}"))?
                            .is_some(),
                    )
                })
            })
            .await
    };
    let as_recipient = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(addressee.did()).unwrap(),
        addressee.as_ref(),
    )
    .unwrap();
    let by_recipient = write(as_recipient, mark("answered")).await;
    assert!(
        match &by_recipient {
            Ok(written) => !written,
            Err(error) => format!("{error:#}").contains("not authorized"),
        },
        "{by_recipient:?}"
    );
    assert_eq!(load(&node, &question.doc_id).await.status, "open");
    assert!(write(agent_access(&node), mark("withdrawn")).await.unwrap());
    assert_eq!(load(&node, &question.doc_id).await.status, "withdrawn");
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn tampering_withhold_ask_or_question_reply_breaks_receipt_signature() {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    };
    let signer = KeyIdentity::generate().unwrap();
    let sign_row = |input: gents_protocol::request_input::RequestInput| {
        let signer = &signer;
        async move {
            let mut create = AgentRequestCreate::base(
                RequestPurpose::Normal,
                "tamper-req",
                RequestScope::new(fixture_root().did(), signer.did(), "did:key:agent", SESSION),
                "Decision on Plan: Small (small)",
                "interactive",
                Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                AgentRequestAdmissionRecord::local_self(signer.did()),
            );
            create.input = input;
            crate::request::admission::sign_agent_request_create(signer, &mut create)
                .await
                .unwrap();
            let mut value = serde_json::to_value(&create).unwrap();
            value.as_object_mut().unwrap().remove("admission");
            value["_docID"] = json!("req-doc-tamper");
            value["admission_kind"] = json!(create.admission.kind.as_str());
            value["admission_signer_did"] = json!(create.admission.signer_did);
            value["admission_signature"] =
                json!(bs58::encode(create.admission.signature).into_string());
            let row: gents_protocol::row::AgentRequestRow = serde_json::from_value(value).unwrap();
            gents_store::identity::request_receipt::verify_request_receipt_signature(&row).unwrap();
            row
        }
    };

    let mut flipped_on = sign_row(gents_protocol::request_input::RequestInput::default()).await;
    flipped_on.input.as_mut().unwrap().withhold_ask = true;
    assert!(
        gents_store::identity::request_receipt::verify_request_receipt_signature(&flipped_on)
            .is_err()
    );

    let mut flipped_off = sign_row(gents_protocol::request_input::RequestInput {
        withhold_ask: true,
        ..Default::default()
    })
    .await;
    flipped_off.input.as_mut().unwrap().withhold_ask = false;
    assert!(
        gents_store::identity::request_receipt::verify_request_receipt_signature(&flipped_off)
            .is_err()
    );

    let reply = QuestionReply {
        source_doc_id: "question-1".into(),
        question_hash: "hash-1".into(),
        answer: QuestionResponse {
            option_ids: vec!["small".into()],
            free_text: Some("note".into()),
            skip: false,
        },
    };
    let mut padded = sign_row(gents_protocol::request_input::RequestInput {
        question_reply: Some(reply.clone()),
        ..Default::default()
    })
    .await;
    padded
        .input
        .as_mut()
        .unwrap()
        .question_reply
        .as_mut()
        .unwrap()
        .answer
        .free_text = Some(" note ".into());
    assert!(
        gents_store::identity::request_receipt::verify_request_receipt_signature(&padded).is_err()
    );

    let mut changed_option = sign_row(gents_protocol::request_input::RequestInput {
        question_reply: Some(reply),
        ..Default::default()
    })
    .await;
    changed_option
        .input
        .as_mut()
        .unwrap()
        .question_reply
        .as_mut()
        .unwrap()
        .answer
        .option_ids = vec!["large".into()];
    assert!(
        gents_store::identity::request_receipt::verify_request_receipt_signature(&changed_option)
            .is_err()
    );
}

#[nuclei::test]
async fn non_owner_cannot_squat_question_answer_under_an_open_question() {
    let node = test_node().await;
    let recipient = fixture_agent(&"e".repeat(64));
    let bystander = fixture_agent(&"f".repeat(64));
    for actor in [recipient.did(), bystander.did()] {
        admit(&node, actor).await;
    }
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[recipient.did()],
        },
    )
    .await;
    let squat = |actor: &Arc<dyn gents_store::identity::NodeIdentity>| {
        let node = node.clone();
        let doc_id = question.doc_id.clone();
        let hash = question_hash(&question.question);
        let actor = actor.clone();
        async move {
            let access = ConfigAccess::local_managed_agent(
                node,
                identity::Did::new(actor.did()).unwrap(),
                actor.as_ref(),
            )
            .unwrap();
            let mutation = {
                use gents_protocol::document_query::{
                    fields::question_answer as fields, Create, Input, Selection,
                };
                Create::new(
                    Input::new()
                        .set(fields::QUESTION_ID, &doc_id)
                        .set(fields::QUESTION_DOC_ID, &doc_id)
                        .set(fields::ANSWERER_DID, actor.did())
                        .set(fields::ANSWER, "{}")
                        .set(fields::QUESTION_HASH, &hash)
                        .set(fields::REPLY_REQUEST_DOC_ID, "squat-req")
                        .set(fields::CREATED_AT, Utc::now().to_rfc3339()),
                )
                .returning(Selection::doc_id())
                .render()
            };
            access
                .transact_write("test.question.squat", |txn| {
                    let mutation = &mutation;
                    Box::pin(async move {
                        txn.run_local_response(mutation).await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
        }
    };
    for attacker in [&recipient, &bystander] {
        let err = squat(attacker)
            .await
            .expect_err("non-owner must be refused by ACP create gate");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("not authorized") || msg.contains("permission") || msg.contains("denied"),
            "expected ACP refusal, got: {msg}"
        );
    }
    assert!(answers_as(&agent_access(&node), &question.doc_id)
        .await
        .is_empty());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn session_reader_and_replier_cannot_read_question_or_squat_question_answer() {
    use crate::test_support::{AgentHome, ClaimedRequest, Stage};
    let home = AgentHome::start("question-replier-squat").await;
    let claimed = ClaimedRequest::client_signed(&home.home, &home.binding)
        .drive(Stage::Claimed)
        .await;
    let replier_binding =
        gents_store::identity::provision_agent_identity(home.store.node_identity.as_ref()).unwrap();
    let replier = gents_store::identity::resolve_agent_identity(
        home.store.node_identity.as_ref(),
        &replier_binding,
    )
    .unwrap();
    let root = ConfigAccess::local_as(
        home.store.node.clone(),
        identity::Did::new(home.node_did()).unwrap(),
    );
    for permission in [
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::DocumentUpdate,
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::DacRelationAdd,
    ] {
        root.grant_node_permission(&identity::Did::new(replier.did()).unwrap(), permission)
            .await
            .unwrap();
    }
    let claimed_req = claimed.lifecycle.request();
    let session_query = {
        use gents_protocol::document_query::{
            fields::agent_session as fields, Filter, Query, Selection,
        };
        Query::select(Selection::doc_id())
            .filter(Filter::eq(fields::SESSION_ID, &claimed_req.session_id))
            .limit(1)
            .render()
    };
    let session_resp = home.user_access.read(&session_query).await.unwrap();
    let session_doc_id = session_resp["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .expect("claimed session has _docID")
        .to_owned();
    let replier_did = identity::Did::new(replier.did()).unwrap();
    home.user_access
        .transact_write("test.question.grant_session_replier", |txn| {
            let session_doc_id = &session_doc_id;
            let replier_did = &replier_did;
            Box::pin(async move {
                txn.add_actor_relationship("AgentSession", session_doc_id, "reader", replier_did)
                    .await?;
                txn.add_actor_relationship("AgentSession", session_doc_id, "replier", replier_did)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    let question = Question::from_payload(&question_text()).unwrap();
    let (_, row) = super::file(
        &home.agent_access,
        super::FileQuestion {
            node_did: home.node_did(),
            addressee_did: home.user.did(),
            session_id: &claimed_req.session_id,
            request_id: &claimed_req.request_id,
            request_doc_id: &claimed.doc_id,
            title: "Plan",
            question: &question,
            occasion: None,
        },
    )
    .await
    .unwrap();

    let replier_access = ConfigAccess::local_managed_agent(
        home.store.node.clone(),
        replier_did.clone(),
        replier.as_ref(),
    )
    .unwrap();
    assert!(
        super::tests::questions_as(&replier_access).await.is_empty(),
        "session reader/replier must not inherit Question read access"
    );

    let squat_mutation = {
        use gents_protocol::document_query::{
            fields::question_answer as fields, Create, Input, Selection,
        };
        Create::new(
            Input::new()
                .set(fields::QUESTION_ID, &row.doc_id)
                .set(fields::QUESTION_DOC_ID, &row.doc_id)
                .set(fields::ANSWERER_DID, replier.did())
                .set(fields::ANSWER, "{}")
                .set(fields::QUESTION_HASH, question_hash(&row.question))
                .set(fields::REPLY_REQUEST_DOC_ID, "replier-squat")
                .set(fields::CREATED_AT, Utc::now().to_rfc3339()),
        )
        .returning(Selection::doc_id())
        .render()
    };
    let err = replier_access
        .transact_write("test.question.replier_squat", |txn| {
            let squat_mutation = &squat_mutation;
            Box::pin(async move {
                txn.run_local_response(squat_mutation).await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .expect_err("session reader/replier must be refused by ACP create gate");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("not authorized") || msg.contains("permission") || msg.contains("denied"),
        "expected ACP refusal, got: {msg}"
    );
    assert!(answers_as(&home.agent_access, &row.doc_id).await.is_empty());
    home.store
        .node
        .shutdown()
        .await
        .expect("shut down test node");
}

#[nuclei::test]
async fn forged_question_authored_by_another_actor_is_refused_at_submit_and_claim() {
    let node = test_node().await;
    let forger = fixture_agent(&"1".repeat(64));
    let victim = person(&node).await;
    let root = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(fixture_root().did()).unwrap(),
    );
    for permission in [
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::DocumentUpdate,
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::DacRelationAdd,
    ] {
        root.grant_node_permission(&identity::Did::new(forger.did()).unwrap(), permission)
            .await
            .unwrap();
    }
    let forger_access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(forger.did()).unwrap(),
        forger.as_ref(),
    )
    .unwrap();
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let now = Utc::now().to_rfc3339();
    let mutation = {
        use gents_protocol::document_query::{fields::question as fields, Create, Input};
        Create::new(
            Input::new()
                .set(fields::QUESTION_KEY, uuid::Uuid::new_v4().to_string())
                .set(fields::NODE_DID, fixture_root().did())
                .set(fields::ASKER_DID, &agent)
                .set(fields::ADDRESSEE_DID, victim.did())
                .set(fields::STATUS, "open")
                .set(fields::TITLE, "Plan")
                .set(fields::QUESTION, question_text())
                .set(fields::SESSION_ID, SESSION)
                .set(fields::REQUEST_ID, "forged-asking")
                .set(fields::REPLY_AGENT_DID, &agent)
                .set(fields::CREATED_AT, &now)
                .set(fields::UPDATED_AT, &now),
        )
        .returning(gents_protocol::document_query::Selection::doc_id())
        .render()
    };
    let victim_did = identity::Did::new(victim.did()).unwrap();
    let agent_did = identity::Did::new(&agent).unwrap();
    let forged_doc = forger_access
        .transact_write("test.question.forge", |txn| {
            let mutation = &mutation;
            let victim_did = &victim_did;
            let agent_did = &agent_did;
            Box::pin(async move {
                let value = txn.run(mutation).await?;
                let doc = gents_store::graphql::created_doc_id(&value, QUESTION_NAME)?;
                txn.add_actor_relationship(QUESTION_NAME, &doc, "recipient", victim_did)
                    .await?;
                txn.add_actor_relationship(QUESTION_NAME, &doc, "recipient", agent_did)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap();
    let forged = load(&node, &forged_doc).await;
    let response = small();
    let content = rendered(&forged, &response);
    let input = gents_protocol::request_input::RequestInput {
        question_reply: Some(reply_to(&forged, &response)),
        ..Default::default()
    };
    let submit = check_submit(
        &access_of(&node, victim.did()),
        &forged.doc_id,
        ReplyRoute {
            node_did: fixture_root().did(),
            agent_did: &agent,
            session_id: SESSION,
        },
        &input,
        &content,
    )
    .await
    .unwrap();
    assert_eq!(
        submit,
        SubmitCheck::Refused(Refusal::Unrouted.describe().to_owned())
    );
    let request = signed(
        &node,
        &victim,
        "forged-reply",
        Sent {
            source: Some(&forged.doc_id),
            origin: "interactive",
            content,
            reply: Some(reply_to(&forged, &response)),
            tamper: false,
        },
    )
    .await;
    let err = claim(&node, &request).await.unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<crate::request::lifecycle::ClaimAdmissionError>(),
            Some(crate::request::lifecycle::ClaimAdmissionError::Refused { owner: "question", subject, reason })
                if subject == &forged.doc_id && reason == Refusal::Unrouted.describe()
        ),
        "{err:#}"
    );
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn recipient_with_document_read_without_document_update_can_answer() {
    let node = test_node().await;
    let reader = KeyIdentity::generate().unwrap();
    let context =
        defra_core::RequestContext::default().with_identity(Some(fixture_root().did().to_owned()));
    for permission in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
    ] {
        node.add_nac_actor_relationship_as(&context, permission.as_str(), reader.did())
            .await
            .unwrap();
    }
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[reader.did()],
        },
    )
    .await;
    let response = small();
    let request = signed(
        &node,
        &reader,
        "read-only-reply",
        Sent {
            source: Some(&question.doc_id),
            origin: "interactive",
            content: rendered(&question, &response),
            reply: Some(reply_to(&question, &response)),
            tamper: false,
        },
    )
    .await;
    claim(&node, &request).await.unwrap();
    assert_eq!(load(&node, &question.doc_id).await.status, "answered");
    let answers = answers_as(&access_of(&node, reader.did()), &question.doc_id).await;
    assert_eq!(answers.len(), 1);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn free_text_only_and_skip_replies_round_trip_through_defradb_and_claim() {
    let node = test_node().await;
    let addressee = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let file_custom = |payload: String| {
        let node = &node;
        let agent = &agent;
        let recipient = addressee.did();
        async move {
            let now = Utc::now().to_rfc3339();
            let mutation = {
                use gents_protocol::document_query::{fields::question as fields, Create, Input};
                Create::new(
                    Input::new()
                        .set(fields::QUESTION_KEY, uuid::Uuid::new_v4().to_string())
                        .set(fields::NODE_DID, fixture_root().did())
                        .set(fields::ASKER_DID, agent)
                        .set(fields::ADDRESSEE_DID, recipient)
                        .set(fields::STATUS, "open")
                        .set(fields::TITLE, "Custom")
                        .set(fields::QUESTION, payload)
                        .set(fields::SESSION_ID, SESSION)
                        .set(fields::REQUEST_ID, "asking")
                        .set(fields::REPLY_AGENT_DID, agent)
                        .set(fields::CREATED_AT, &now)
                        .set(fields::UPDATED_AT, &now),
                )
                .returning(gents_protocol::document_query::Selection::doc_id())
                .render()
            };
            let recipient_did = identity::Did::new(recipient).unwrap();
            let doc = agent_access(node)
                .transact_write("test.question.custom", |txn| {
                    let mutation = &mutation;
                    let recipient_did = &recipient_did;
                    Box::pin(async move {
                        let value = txn.run(mutation).await?;
                        let doc = gents_store::graphql::created_doc_id(&value, QUESTION_NAME)?;
                        txn.add_actor_relationship(QUESTION_NAME, &doc, "recipient", recipient_did)
                            .await?;
                        Ok::<_, anyhow::Error>(doc)
                    })
                })
                .await
                .unwrap();
            load(node, &doc).await
        }
    };

    let free_text_q = file_custom(
        json!({
            "prompt": "Provide deployment notes",
            "options": [],
            "allow_free_text": true,
        })
        .to_string(),
    )
    .await;
    let free_text_resp = QuestionResponse {
        option_ids: Vec::new(),
        free_text: Some("Ship after tests".into()),
        skip: false,
    };
    let free_text_req = signed(
        &node,
        &addressee,
        "free-text-reply",
        Sent {
            source: Some(&free_text_q.doc_id),
            origin: "interactive",
            content: rendered(&free_text_q, &free_text_resp),
            reply: Some(reply_to(&free_text_q, &free_text_resp)),
            tamper: false,
        },
    )
    .await;
    claim(&node, &free_text_req).await.unwrap();
    assert_eq!(load(&node, &free_text_q.doc_id).await.status, "answered");
    let [ft_answer] = answers_as(&access_of(&node, addressee.did()), &free_text_q.doc_id)
        .await
        .try_into()
        .unwrap();
    let decoded_ft: QuestionResponse = serde_json::from_str(&ft_answer.answer).unwrap();
    assert_eq!(decoded_ft, free_text_resp);

    let skip_q = file_custom(
        json!({
            "prompt": "Optional preference",
            "options": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}],
            "optional": true,
        })
        .to_string(),
    )
    .await;
    let skip_resp = QuestionResponse {
        option_ids: Vec::new(),
        free_text: None,
        skip: true,
    };
    let skip_req = signed(
        &node,
        &addressee,
        "skip-reply",
        Sent {
            source: Some(&skip_q.doc_id),
            origin: "interactive",
            content: rendered(&skip_q, &skip_resp),
            reply: Some(reply_to(&skip_q, &skip_resp)),
            tamper: false,
        },
    )
    .await;
    claim(&node, &skip_req).await.unwrap();
    assert_eq!(load(&node, &skip_q.doc_id).await.status, "answered");
    let [sk_answer] = answers_as(&access_of(&node, addressee.did()), &skip_q.doc_id)
        .await
        .try_into()
        .unwrap();
    let decoded_sk: QuestionResponse = serde_json::from_str(&sk_answer.answer).unwrap();
    assert_eq!(decoded_sk, skip_resp);

    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn a_list_serves_only_the_questions_put_to_the_reader() {
    use gents_protocol::operations::question::{QuestionListInput, QuestionListScope};
    let node = test_node().await;
    let addressee = person(&node).await;
    let bystander = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let mut filed = Vec::new();
    for _ in 0..2 {
        let question = file(
            &node,
            Filed {
                asker: None,
                session_id: SESSION,
                reply_agent_did: &agent,
                status: "open",
                recipients: &[addressee.did(), bystander.did()],
            },
        )
        .await;
        filed.push(question.doc_id);
    }
    let listed = |did: &str, limit: u64| {
        let access = access_of(&node, did);
        async move {
            crate::operations::question::list(
                &access,
                &QuestionListInput {
                    node_did: fixture_root().did().to_owned(),
                    scope: QuestionListScope::All,
                    session_id: None,
                    limit,
                },
            )
            .await
            .unwrap()
            .into_iter()
            .map(|view| view.doc_id)
            .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        listed(addressee.did(), 10).await,
        vec![filed[1].clone(), filed[0].clone()]
    );
    assert_eq!(listed(addressee.did(), 1).await, vec![filed[1].clone()]);
    assert!(listed(bystander.did(), 10).await.is_empty());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn a_question_shows_its_answer_once_claimed() {
    let node = test_node().await;
    let addressee = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[addressee.did()],
        },
    )
    .await;
    let access = access_of(&node, addressee.did());
    let shown = crate::operations::question::get(&access, &question.doc_id)
        .await
        .unwrap();
    assert_eq!(
        shown.question,
        Question::from_payload(&question.question).unwrap()
    );
    assert_eq!(shown.question_hash, question_hash(&question.question));
    assert_eq!(shown.answer, None);
    let response = small();
    let request = signed(
        &node,
        &addressee,
        "reply",
        Sent {
            source: Some(&question.doc_id),
            origin: "interactive",
            content: rendered(&question, &response),
            reply: Some(reply_to(&question, &response)),
            tamper: false,
        },
    )
    .await;
    claim(&node, &request).await.unwrap();
    let shown = crate::operations::question::get(&access, &question.doc_id)
        .await
        .unwrap();
    assert_eq!(shown.status, "answered");
    let answer = shown.answer.clone().unwrap();
    assert_eq!(
        (
            answer.answerer_did.as_str(),
            &answer.response,
            answer.reply_request_doc_id.as_deref()
        ),
        (addressee.did(), &response, Some(request.doc_id.as_str()))
    );
    use crate::operations::question::reply_outcome;
    use gents_protocol::operations::question::QuestionOperationError;
    assert_eq!(
        reply_outcome(&shown, &request.doc_id, None).unwrap(),
        answer
    );
    for (reply, reason, expected) in [
        ("later", Some("refused here"), "refused here"),
        ("later", None, "another reply answered the question first"),
    ] {
        match reply_outcome(&shown, reply, reason) {
            Err(QuestionOperationError::Refused(found)) => assert_eq!(found, expected),
            other => panic!("{other:?}"),
        }
    }
    let mut unanswered = shown.clone();
    unanswered.answer = None;
    match reply_outcome(&unanswered, &request.doc_id, None) {
        Err(QuestionOperationError::Refused(found)) => {
            assert_eq!(found, "the reply did not answer the question")
        }
        other => panic!("{other:?}"),
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn malformed_question_row_does_not_dos_list_and_is_refused_by_get() {
    use gents_protocol::operations::question::{
        QuestionListInput, QuestionListScope, QuestionOperationError,
    };
    let node = test_node().await;
    let addressee = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let valid = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[addressee.did()],
        },
    )
    .await;
    let now = Utc::now().to_rfc3339();
    let malformed_mutation = {
        use gents_protocol::document_query::{fields::question as fields, Create, Input};
        Create::new(
            Input::new()
                .set(fields::QUESTION_KEY, uuid::Uuid::new_v4().to_string())
                .set(fields::NODE_DID, fixture_root().did())
                .set(fields::ASKER_DID, &agent)
                .set(fields::ADDRESSEE_DID, addressee.did())
                .set(fields::STATUS, "open")
                .set(fields::TITLE, "Malformed")
                .set(fields::QUESTION, "{not valid json")
                .set(fields::SESSION_ID, SESSION)
                .set(fields::REQUEST_ID, "asking")
                .set(fields::REPLY_AGENT_DID, &agent)
                .set(fields::CREATED_AT, &now)
                .set(fields::UPDATED_AT, &now),
        )
        .returning(gents_protocol::document_query::Selection::doc_id())
        .render()
    };
    let recipient_did = identity::Did::new(addressee.did()).unwrap();
    let malformed_doc = agent_access(&node)
        .transact_write("test.question.malformed", |txn| {
            let mutation = &malformed_mutation;
            let recipient_did = &recipient_did;
            Box::pin(async move {
                let value = txn.run(mutation).await?;
                let doc = gents_store::graphql::created_doc_id(&value, QUESTION_NAME)?;
                txn.add_actor_relationship(QUESTION_NAME, &doc, "recipient", recipient_did)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap();

    let access = access_of(&node, addressee.did());
    let listed = crate::operations::question::list(
        &access,
        &QuestionListInput {
            node_did: fixture_root().did().to_owned(),
            scope: QuestionListScope::Open,
            session_id: None,
            limit: 10,
        },
    )
    .await
    .expect("malformed row must be skipped rather than DoSing list");
    assert_eq!(
        listed
            .iter()
            .map(|view| view.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec![valid.doc_id.as_str()]
    );
    assert!(matches!(
        crate::operations::question::get(&access, &malformed_doc).await,
        Err(QuestionOperationError::Missing)
    ));
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn forged_question_is_filtered_from_list_and_refused_by_get() {
    use gents_protocol::operations::question::{
        QuestionListInput, QuestionListScope, QuestionOperationError,
    };
    let node = test_node().await;
    let forger = fixture_agent(&"2".repeat(64));
    let victim = person(&node).await;
    let root = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(fixture_root().did()).unwrap(),
    );
    for permission in [
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::DocumentUpdate,
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::DacRelationAdd,
    ] {
        root.grant_node_permission(&identity::Did::new(forger.did()).unwrap(), permission)
            .await
            .unwrap();
    }
    let forger_access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(forger.did()).unwrap(),
        forger.as_ref(),
    )
    .unwrap();
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let genuine = file(
        &node,
        Filed {
            asker: None,
            session_id: SESSION,
            reply_agent_did: &agent,
            status: "open",
            recipients: &[victim.did()],
        },
    )
    .await;
    let now = Utc::now().to_rfc3339();
    let forged_mutation = {
        use gents_protocol::document_query::{fields::question as fields, Create, Input};
        Create::new(
            Input::new()
                .set(fields::QUESTION_KEY, uuid::Uuid::new_v4().to_string())
                .set(fields::NODE_DID, fixture_root().did())
                .set(fields::ASKER_DID, &agent)
                .set(fields::ADDRESSEE_DID, victim.did())
                .set(fields::STATUS, "open")
                .set(fields::TITLE, "Forged")
                .set(fields::QUESTION, question_text())
                .set(fields::SESSION_ID, SESSION)
                .set(fields::REQUEST_ID, "forged-list")
                .set(fields::REPLY_AGENT_DID, &agent)
                .set(fields::CREATED_AT, &now)
                .set(fields::UPDATED_AT, &now),
        )
        .returning(gents_protocol::document_query::Selection::doc_id())
        .render()
    };
    let victim_did = identity::Did::new(victim.did()).unwrap();
    let forged_doc = forger_access
        .transact_write("test.question.forge_list", |txn| {
            let mutation = &forged_mutation;
            let victim_did = &victim_did;
            Box::pin(async move {
                let value = txn.run(mutation).await?;
                let doc = gents_store::graphql::created_doc_id(&value, QUESTION_NAME)?;
                txn.add_actor_relationship(QUESTION_NAME, &doc, "recipient", victim_did)
                    .await?;
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap();

    let access = access_of(&node, victim.did());
    let listed = crate::operations::question::list(
        &access,
        &QuestionListInput {
            node_did: fixture_root().did().to_owned(),
            scope: QuestionListScope::All,
            session_id: None,
            limit: 10,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|view| view.doc_id.as_str())
            .collect::<Vec<_>>(),
        vec![genuine.doc_id.as_str()]
    );
    assert!(matches!(
        crate::operations::question::get(&access, &forged_doc).await,
        Err(QuestionOperationError::Missing)
    ));
    node.shutdown().await.expect("shut down test node");
}
