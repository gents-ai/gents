use std::collections::BTreeSet;

use gents_observe::observe::adapter_projection::{
    build_adapter_projection, AdapterProjection, AdapterProjectionEnvelope, ProjectionContext,
};
use gents_protocol::adapter_projection_kind::AdapterProjectionKind;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ProjectionDelegation {
    parent_request_id: String,
    child_request_id: String,
    parent_tool_call_id: Option<String>,
}

fn projection_delegations(envelope: &AdapterProjectionEnvelope) -> BTreeSet<ProjectionDelegation> {
    match &envelope.output {
        AdapterProjection::AtifTrajectory(projection) => projection
            .steps
            .iter()
            .flat_map(|step| {
                step.tool_calls
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(move |tool| (step, tool))
            })
            .filter_map(|(step, tool)| {
                let extra = tool.extra.as_ref()?;
                Some(ProjectionDelegation {
                    parent_request_id: step
                        .extra
                        .as_ref()
                        .and_then(|extra| extra.get("request_id"))
                        .and_then(Value::as_str)?
                        .to_string(),
                    child_request_id: extra.get("child_request_id")?.as_str()?.to_string(),
                    parent_tool_call_id: Some(tool.tool_call_id.clone()),
                })
            })
            .collect(),
        _ => BTreeSet::new(),
    }
}

#[nuclei::test]
async fn an_agent_new_row_links_the_request_it_caused() {
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        published_session_message, PublishedAdmissionOptions,
    };
    let message = published_session_message(PublishedAdmissionOptions {
        name: "timeline-caused-request".to_owned(),
        real_identity: true,
        await_mode: gents_protocol::tool_call::AwaitMode::Background,
        composition: gents_automation::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = message.admission.node.clone();
    let access = &message.admission.client;
    let caller_request_id =
        gents_session::request::binding::load_agent_request_by_doc_id_with_access(
            access,
            message.admission.tool.request_doc_id().unwrap(),
        )
        .await
        .unwrap()
        .unwrap()
        .request_id;
    let child = access.execute(&format!(
        r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{}"}}}}, limit: 2) {{_docID node_did requester_did agent_did session_doc_id}} }}"#,
        gents_store::graphql::escape_graphql_string(&message.caused_request_doc_id),
    )).await.unwrap();
    let [child] = child["data"]["AgentRequest"].as_array().unwrap().as_slice() else {
        panic!("the User owning the Node and Agent must observe the caused request: {child}");
    };
    let agent = message
        .admission
        .tool
        .access()
        .unwrap()
        .actor_did()
        .unwrap();
    assert_eq!(child["node_did"], message.admission.node_did);
    assert_eq!(child["requester_did"], agent);
    assert_eq!(child["agent_did"], agent);
    let session_doc = child["session_doc_id"]
        .as_str()
        .expect("caused request session");
    let session = access.execute(&format!(
        r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}, limit: 2) {{_docID node_did requester_did agent_did}} }}"#,
        gents_store::graphql::escape_graphql_string(session_doc),
    )).await.unwrap();
    let [session] = session["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("the User owning the Node and Agent must observe the caused session: {session}");
    };
    assert_eq!(session["_docID"], session_doc);
    assert_eq!(session["node_did"], message.admission.node_did);
    assert_eq!(session["requester_did"], agent);
    assert_eq!(session["agent_did"], agent);
    let tool_call_id = message.admission.tool.tool_call_id().to_owned();
    let rows = gents_observe::observe::run_timeline_fetch::load_run_timeline_rows(
        access,
        &caller_request_id,
    )
    .await
    .unwrap();
    let row = rows
        .tool_calls
        .iter()
        .find(|row| row.tool_call_id == tool_call_id)
        .expect("agent_new row in the timeline");
    assert_eq!(
        row.child_request_id.as_deref(),
        Some(message.caused_request_id.as_str())
    );

    let timeline = gents_observe::observe::run_timeline::build::build_run_timeline(rows);
    let envelope = build_adapter_projection(
        AdapterProjectionKind::AtifTrajectory,
        &timeline,
        &ProjectionContext::default(),
    );
    assert!(
        projection_delegations(&envelope).contains(&ProjectionDelegation {
            parent_request_id: caller_request_id,
            child_request_id: message.caused_request_id.clone(),
            parent_tool_call_id: Some(tool_call_id),
        })
    );
    node.shutdown().await.expect("node shutdown");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}
