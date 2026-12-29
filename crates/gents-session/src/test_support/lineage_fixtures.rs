use std::collections::BTreeMap;

use gents_protocol::request_admission::RequestPurpose;
use gents_store::graphql::escape_graphql_string;
use serde_json::Value;

/// The DID of [`fixture_signer`]; sessions it starts carry receipts it signed.
pub const FIXTURE_DID: &str = "did:key:z6MkvDqGT54cXesYGvABpF1UapVNwjCqRcafi4Px6Thv5T3Z";

/// A started node with its own node identity, for fixtures that write rows as that node.
pub async fn started_node(name: &str) -> gents_store::test_support::TestStore {
    gents_store::test_support::TestStore::start(name, crate::test_support::no_lifecycle_plugins())
        .await
}

/// A fixed test key, so fixture rows can name its DID as a constant.
pub fn fixture_signer() -> gents_store::identity::KeyIdentity {
    use gents_store::identity::NodeIdentity as _;
    let signer = fixture_key(7);
    assert_eq!(signer.did(), FIXTURE_DID);
    signer
}

/// The test key `seed` always derives.
pub fn fixture_key(seed: u8) -> gents_store::identity::KeyIdentity {
    use std::io::Write as _;
    // A named temporary file is created private to its owner, as a key must be.
    let mut key = tempfile::NamedTempFile::new().unwrap();
    key.write_all(&crypto::ed25519_key_from_seed(&[seed; 32]).unwrap())
        .unwrap();
    gents_store::identity::KeyIdentity::load_existing(key.path(), None).unwrap()
}

/// Write `session` as creation writes a started session: the immutable
/// starter index at create, then the receipt `signer`, its requester, signs for
/// the created physical document, binding `source`, `parent` and `opening`.
pub async fn create_started_session(
    node: &defra_node::Node,
    signer: &gents_store::identity::KeyIdentity,
    session: gents_protocol::session::AgentSession,
    source: gents_protocol::session::SessionReference,
    parent: &str,
    opening: &str,
    cause: gents_protocol::session::SessionCreationCause,
) -> String {
    let doc_id = open_session(node, &session, Some(&source)).await;
    record_start(
        node, signer, &doc_id, session, source, parent, opening, cause,
    )
    .await;
    doc_id
}

/// Create `session`, indexed under the session that starts it.
pub async fn open_session(
    node: &defra_node::Node,
    session: &gents_protocol::session::AgentSession,
    source: Option<&gents_protocol::session::SessionReference>,
) -> String {
    let mut input = serde_json::to_value(session).unwrap();
    if let Some(source) = source {
        input["started_by_node_did"] = source.node_did.clone().into();
        input["started_by_session_id"] = source.session_id.clone().into();
    }
    let input = gents_protocol::graphql::graphql_input_literal(&input).unwrap();
    run(
        node,
        format!("mutation {{ create_AgentSession(input: {input}) {{ _docID }} }}"),
        "AgentSession",
    )
    .await
}

async fn update_provenance(
    node: &defra_node::Node,
    doc_id: &str,
    provenance: &gents_protocol::session::SessionProvenance,
) {
    let input = gents_protocol::graphql::graphql_input_literal(
        &serde_json::json!({ "provenance": provenance }),
    )
    .unwrap();
    let response = node
        .execute(&format!(
            r#"mutation {{ update_AgentSession(docID: "{}", input: {input}) {{ _docID }} }}"#,
            escape_graphql_string(doc_id)
        ))
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
}

#[allow(clippy::too_many_arguments)]
async fn record_start(
    node: &defra_node::Node,
    signer: &gents_store::identity::KeyIdentity,
    doc_id: &str,
    session: gents_protocol::session::AgentSession,
    source: gents_protocol::session::SessionReference,
    parent: &str,
    opening: &str,
    cause: gents_protocol::session::SessionCreationCause,
) {
    let provenance =
        started_provenance(signer, doc_id, session, source, parent, opening, cause).await;
    update_provenance(node, doc_id, &provenance).await;
}

/// `session`'s provenance once `opening` is written: started by `source`'s
/// request `parent`, as the receipt `signer`, its requester, signs says.
pub async fn started_provenance(
    signer: &dyn gents_store::identity::NodeIdentity,
    doc_id: &str,
    session: gents_protocol::session::AgentSession,
    source: gents_protocol::session::SessionReference,
    parent: &str,
    opening: &str,
    cause: gents_protocol::session::SessionCreationCause,
) -> gents_protocol::session::SessionProvenance {
    use gents_protocol::session::{
        SessionCreationReceipt, SessionCreationStarter, SessionProvenance,
    };
    assert_eq!(
        session.requester_did.as_deref(),
        Some(signer.did()),
        "the requester signs the receipt"
    );
    let mut receipt = SessionCreationReceipt {
        node_did: session.node_did,
        session_id: session.session_id,
        session_doc_id: doc_id.to_owned(),
        requester_did: session.requester_did,
        agent_did: session.agent_did,
        opening_request_doc_id: opening.to_owned(),
        cause,
        cause_binding: "fixture-call".to_owned(),
        starter: Some(SessionCreationStarter {
            source: source.clone(),
            parent_request_doc_id: parent.to_owned(),
        }),
        signature: Vec::new(),
    };
    receipt.signature = signer.sign(&receipt.signing_payload()).await.unwrap();
    SessionProvenance {
        parent_request_doc_id: Some(parent.to_owned()),
        opening_request_doc_id: Some(opening.to_owned()),
        started_by: Some(source),
        creation_receipt: Some(receipt),
        ..session.provenance.unwrap_or_default()
    }
}

/// A fixture session of the Agent `did` with no provenance.
pub fn fixture_session(did: &str, session_id: &str) -> gents_protocol::session::AgentSession {
    gents_protocol::session::AgentSession {
        session_id: session_id.into(),
        node_did: did.into(),
        requester_did: Some(did.into()),
        agent_did: did.into(),
        created_at: "2026-09-26T00:00:00Z".into(),
        closed_at: None,
        archived_at: None,
        archive_revision: 0,
        stopped_at: None,
        title: None,
        tags: Vec::new(),
        provenance: None,
        observation: None,
    }
}

async fn run(node: &defra_node::Node, mutation: String, collection: &str) -> String {
    let response = node
        .execute(&gents_store::test_support::filed_rows(node, &mutation).await)
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    gents_store::graphql::single_mutation_document(&response, &format!("create_{collection}"))
        .unwrap()
        .and_then(|document| document["_docID"].as_str().map(str::to_owned))
        .expect("created doc id")
}

/// One lineage-case row as a `create_AgentRequest` input. Every delivered
/// field is written where its native representation lives; a field with
/// none stops the test.
fn request_input(
    row: &Value,
    did: &str,
    ids: &BTreeMap<String, String>,
    case_ids: &[&str],
    nonce: u32,
) -> String {
    let quoted = |text: &str| format!("\"{}\"", escape_graphql_string(text));
    let mut input = vec![
        format!("node_did: {}", quoted(did)),
        format!("requester_did: {}", quoted(did)),
        format!("agent_did: {}", quoted(did)),
        r#"content: "work", lifecycle_state: "completed", backend_id: "", execution_origin: "interactive", failure_reason: "", retry_count: 0"#.to_owned(),
        format!("execution_lease_secs: {nonce}"),
    ];
    for (field, value) in row.as_object().expect("case row") {
        match (field.as_str(), value) {
            ("_docID", Value::String(id)) => input.push(format!("request_id: {}", quoted(id))),
            ("session_id", Value::String(id)) => {
                input.push(format!("session_id: {}", quoted(id)));
            }
            ("created_at", Value::Number(millis)) => {
                let at = chrono::DateTime::from_timestamp_millis(millis.as_i64().unwrap())
                    .expect("epoch milliseconds")
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                input.push(format!("created_at: {}", quoted(&at)));
            }
            ("is_public", Value::Bool(public)) => {
                let purpose = if *public {
                    RequestPurpose::PUBLIC
                } else {
                    RequestPurpose::TitleAudit
                };
                input.push(format!("purpose: {}", quoted(purpose.as_str())));
            }
            ("caused_by_parent_request_doc_id", Value::String(cause)) => {
                let native = ids.get(cause).map(String::as_str).unwrap_or_else(|| {
                    assert!(
                        !case_ids.contains(&cause.as_str()),
                        "plan_contradiction: cause {cause} is written after its row"
                    );
                    cause
                });
                input.push(format!(
                    "caused_by_parent_request_doc_id: {}",
                    quoted(native)
                ));
            }
            ("caused_by_parent_tool_call_doc_id", Value::String(call)) => {
                input.push(format!(
                    "caused_by_parent_tool_call_doc_id: {}",
                    quoted(call)
                ));
            }
            // The recorded opener is session provenance, written after the rows.
            ("opening_request_doc_id", _) => {}
            (_, Value::Null) => {}
            _ => panic!("plan_contradiction: case-row field {field} has no native form"),
        }
    }
    input.join(", ")
}

fn same_group<'a>(rows: &'a [Value], row: &Value) -> Vec<&'a Value> {
    rows.iter()
        .filter(|other| {
            other["session_id"] == row["session_id"] && other["created_at"] == row["created_at"]
        })
        .collect()
}

fn ready_to_write(group: &[&Value], ids: &BTreeMap<String, String>, case_ids: &[&str]) -> bool {
    group.iter().all(|member| {
        member["caused_by_parent_request_doc_id"]
            .as_str()
            .is_none_or(|cause| ids.contains_key(cause) || !case_ids.contains(&cause))
    })
}

/// Write a lineage case's rows, then one session per `session_id`, into
/// `node`. Returns each row's model `_docID` mapped to its native one.
///
/// DefraDB derives a native `_docID` from document content, so ids cannot
/// follow the model's id order. Rows of one session that share `created_at`
/// are written as one group, re-created with a different `execution_lease_secs`
/// (which no reader selects) until their native order matches the model's.
pub async fn seed_lineage_case(
    node: &defra_node::Node,
    case: &Value,
    did: &str,
) -> BTreeMap<String, String> {
    let rows = case["rows"].as_array().expect("case rows");
    let text = |row: &Value, field: &str| row[field].as_str().map(str::to_owned);
    let model_id = |row: &Value| text(row, "_docID").expect("row _docID");
    let case_ids: Vec<String> = rows.iter().map(model_id).collect();
    let case_ids: Vec<&str> = case_ids.iter().map(String::as_str).collect();
    let mut session_docs = BTreeMap::<&str, String>::new();
    for row in rows {
        let session = row["session_id"].as_str().expect("row session_id");
        if session_docs.contains_key(session) {
            continue;
        }
        let start = SessionStart::of(rows, session);
        let source = start
            .opening
            .and(start.source)
            .map(|source| session_reference(did, source));
        let doc = open_session(node, &fixture_session(did, session), source.as_ref()).await;
        session_docs.insert(session, doc);
    }
    let mut ids = BTreeMap::<String, String>::new();
    loop {
        let next = rows
            .iter()
            .filter(|row| !ids.contains_key(&model_id(row)))
            .map(|row| same_group(rows, row))
            .find(|group| ready_to_write(group, &ids, &case_ids));
        let Some(group) = next else { break };
        let mut settled = false;
        for attempt in 0..64 {
            let mut written = Vec::new();
            for member in &group {
                let input = request_input(member, did, &ids, &case_ids, 3 + attempt);
                let mutation = format!(
                    "mutation {{ create_AgentRequest(input: {{ {input} }}) {{ _docID }} }}"
                );
                written.push((model_id(member), run(node, mutation, "AgentRequest").await));
            }
            let mut by_model = written.clone();
            by_model.sort();
            settled = by_model.windows(2).all(|pair| pair[0].1 < pair[1].1);
            if settled {
                ids.extend(written);
                break;
            }
            for (_, native) in written {
                let response = node
                    .execute(&format!(
                        r#"mutation {{ delete_AgentRequest(docID: "{}") {{ _docID }} }}"#,
                        escape_graphql_string(&native)
                    ))
                    .await;
                assert!(!response.has_errors(), "{:?}", response.errors);
            }
        }
        assert!(settled, "no native id order matched after 64 attempts");
    }
    assert!(
        rows.iter().all(|row| ids.contains_key(&model_id(row))),
        "plan_contradiction: a lineage row is caused by a row that is never written"
    );
    let mapped = |id: &str| ids.get(id).cloned().unwrap_or_else(|| id.to_owned());
    for (session, doc) in session_docs {
        let start = SessionStart::of(rows, session);
        // A recorded opening is creation evidence; its receipt names the starter.
        if let (Some(parent), Some(source), Some(opening)) =
            (start.parent, start.source, start.opening)
        {
            record_start(
                node,
                &fixture_signer(),
                &doc,
                fixture_session(did, session),
                session_reference(did, source),
                &mapped(parent),
                &mapped(opening),
                gents_protocol::session::SessionCreationCause::AgentNew,
            )
            .await;
        } else if start.parent.is_some() || start.opening.is_some() {
            let provenance = gents_protocol::session::SessionProvenance {
                parent_request_doc_id: start.parent.map(mapped),
                opening_request_doc_id: start.opening.map(mapped),
                ..Default::default()
            };
            update_provenance(node, &doc, &provenance).await;
        }
    }
    ids
}

/// What a case's rows record of how `session` began.
struct SessionStart<'a> {
    parent: Option<&'a str>,
    source: Option<&'a str>,
    opening: Option<&'a str>,
}

impl<'a> SessionStart<'a> {
    fn of(rows: &'a [Value], session: &str) -> Self {
        let own = || rows.iter().filter(|row| row["session_id"] == session);
        let mut openings: Vec<&str> = own()
            .filter_map(|row| row["opening_request_doc_id"].as_str())
            .collect();
        openings.dedup();
        assert!(
            openings.len() <= 1,
            "plan_contradiction: {session} records two opening requests"
        );
        let parent = own().find_map(|row| row["caused_by_parent_request_doc_id"].as_str());
        let source = parent.and_then(|parent| {
            rows.iter()
                .find(|row| row["_docID"].as_str() == Some(parent))?["session_id"]
                .as_str()
        });
        Self {
            parent,
            source,
            opening: openings.first().copied(),
        }
    }
}

pub fn session_reference(did: &str, session: &str) -> gents_protocol::session::SessionReference {
    gents_protocol::session::SessionReference {
        node_did: did.to_owned(),
        session_id: session.to_owned(),
        requester_did: Some(did.to_owned()),
    }
}
