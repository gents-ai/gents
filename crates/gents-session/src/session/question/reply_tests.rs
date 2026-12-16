use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use defra_node::Node as EmbeddedNode;
use gents_protocol::mailbox_question::{MailboxQuestionAnswer, MailboxQuestionReply};
use gents_protocol::question::{Question, QuestionResponse};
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

fn reply_to(question: &QuestionRow, response: &QuestionResponse) -> MailboxQuestionReply {
    MailboxQuestionReply {
        question_version: None,
        source_doc_id: question.doc_id.clone(),
        question_hash: question_hash(&question.question),
        answer: MailboxQuestionAnswer {
            option_ids: response.option_ids.clone(),
            free_text: response.free_text.clone(),
            skip: response.skip.then_some(true),
            question_hash: None,
        },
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
    reply: Option<MailboxQuestionReply>,
    tamper: bool,
}

async fn signed(
    node: &EmbeddedNode,
    signer: &KeyIdentity,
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
    let response = node.execute(&create.graphql_mutation().unwrap()).await;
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
                asker: input.signer_is_asker.then(|| signer.did()),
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
        let request = signed(
            &node,
            &signer,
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
                        .set(fields::QUESTION_DOC_ID, &question.doc_id)
                        .set(fields::ANSWERER_DID, signer.did())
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
    let asker = person(&node).await;
    let agent = fixture_agent(AGENT_NONCE).did().to_owned();
    let question = file(
        &node,
        Filed {
            asker: Some(asker.did()),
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
        &asker,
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
