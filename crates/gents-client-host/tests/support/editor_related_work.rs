use anyhow::{Context, Result};
use gents_documents::apply_desired_state_plan;
use gents_documents::{load_agent_context_and_tools_in_txn, AgentTools};
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_inference::test_support::scripted_backend::{ScriptedBackend, StreamResponse};
use gents_store::{collection::Collection, config_client::ConfigAccess};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

pub const PROMPT: &str = "Start the two related-work fixtures.";
pub const REPLY: &str = "Both related sessions are running.";
const WORKERS: [(&str, &str); 2] = [
    ("Inspect layout", "RELATED_LAYOUT_WORK"),
    ("Check history", "RELATED_HISTORY_WORK"),
];

/// Releases the related worker at the index.
const GATES: [&str; 2] = ["related-0", "related-1"];

pub struct Provider {
    fail_history: bool,
    profile_commands: bool,
}
impl Provider {
    pub fn new(fail_history: bool, profile_commands: bool) -> Self {
        Self {
            fail_history,
            profile_commands,
        }
    }
    pub fn reply(&self, request: &Value) -> Option<StreamResponse> {
        let messages = request["messages"].as_array()?;
        let has_user = |expected: &str| {
            messages.iter().any(|message| {
                message["role"] == "user"
                    && match &message["content"] {
                        Value::String(text) => text.ends_with(expected),
                        Value::Array(parts) => parts.iter().any(|part| {
                            part["text"]
                                .as_str()
                                .is_some_and(|text| text.ends_with(expected))
                        }),
                        _ => false,
                    }
            })
        };
        if self.profile_commands {
            if let Some(action) = super::editor_command_output::reply(request) {
                return Some(action);
            }
        }
        for (index, (_, prompt)) in WORKERS.iter().enumerate() {
            if has_user(prompt) {
                if index == 1 && self.fail_history {
                    return Some(StreamResponse::status(
                        axum::http::StatusCode::BAD_REQUEST.as_u16(),
                        json!({"error":{"message":"Related history fixture refused the provider request","type":"invalid_request_error"}}).to_string(),
                    ).after(GATES[index]));
                }
                return Some(
                    StreamResponse::text(format!("{} complete.", WORKERS[index].0))
                        .after(GATES[index]),
                );
            }
        }
        if !has_user(PROMPT) {
            return None;
        }
        for (index, (title, prompt)) in WORKERS.iter().enumerate() {
            let call = format!("related-worker-{index}");
            if !messages
                .iter()
                .any(|message| message["role"] == "tool" && message["tool_call_id"] == call)
            {
                return Some(StreamResponse::tool_call(
                    &call,
                    "agent",
                    json!({"argv": ["new", format!("related-worker-{index}")], "options": {"prompt": prompt, "title": title}}).to_string(),
                ));
            }
        }
        Some(StreamResponse::text(REPLY))
    }
    pub async fn release_when_requested(
        &self,
        root: &Path,
        backend: &ScriptedBackend,
    ) -> Result<()> {
        for (index, gate) in GATES.iter().enumerate() {
            nuclei::time::timeout(
                Duration::from_secs(90),
                crate::support::wait_for_file(&root.join(format!("release-related-{index}"))),
            )
            .await
            .context("editor did not release the related worker")??;
            backend.release(gate);
        }
        Ok(())
    }
}

pub async fn configure(
    access: &ConfigAccess,
    node: &str,
    agent: &str,
    identity: &dyn gents_store::identity::NodeIdentity,
) -> Result<()> {
    let bindings = WORKERS
        .iter()
        .map(|_| gents_store::identity::provision_agent_identity(identity))
        .collect::<Result<Vec<_>, _>>()?;
    let bindings = bindings.as_slice();
    access.transact_write("test.editor.related_work.configure", |txn| {
        Box::pin(async move {
            let (context, tools) = load_agent_context_and_tools_in_txn(txn, node, agent).await?;
            let mut tools = tools.context("fixture agent tools")?;
            let (_, base) = gents_documents::read_desired_state_record_in_txn(txn, Collection::Agent, node, agent).await?.context("fixture agent")?;
            // Text-only workers must not inherit the parent's workspace tools.
            let mut context = context.context("fixture agent context")?;
            context.context_id = "related-worker-context".into();
            context.tools_id = None;
            let mut documents = vec![(Collection::AgentContext, serde_json::to_value(&context)?)];
            let targets: Vec<_> = (0..WORKERS.len()).map(|index| format!("related-worker-{index}")).collect();
            for (target, binding) in targets.iter().zip(bindings) {
                let mut worker = base.clone();
                worker["context_id"] = json!(context.context_id);
                worker["agent_did"] = json!(binding.agent_did);
                worker["creation_nonce"] = json!(binding.creation_nonce);
                documents.push((Collection::Agent, worker));
                documents.push((Collection::AgentTarget, json!({"node_did":node,"target_id":target,"name":target,"target_node_did":node,"agent_did":binding.agent_did})));
            }
            tools.agents = Some(AgentTools { enabled: Some(true), target_ids: targets });
            documents.push((Collection::Tools, serde_json::to_value(tools)?));
            let plan = DesiredStateApplyPlan::new(documents.into_iter().map(|(collection, value)| DesiredStateApplyDocument {collection, add:value.clone(), update:value}).collect())?;
            apply_desired_state_plan(txn, &plan, &gents_inference::resolved::ProviderProfilePolicy).await?;
            Ok(())
        })
    }).await
}
pub async fn verify(
    access: &ConfigAccess,
    node: &str,
    session: &str,
    author: &str,
    root: &Path,
    fail_history: bool,
    profile_commands: bool,
) -> Result<Value> {
    use anyhow::ensure;
    use gents_protocol::row::AgentRequestRow;
    use gents_store::graphql::escape_graphql_string as escape;
    let response = access
        .execute(&format!(
            "{{ AgentRequest(filter: {{node_did: {{_eq: \"{}\"}}}}) {{ {} }} }}",
            escape(node),
            gents::SIGNED_REQUEST_FIELDS
        ))
        .await?;
    let rows: Vec<AgentRequestRow> =
        serde_json::from_value(response["data"]["AgentRequest"].clone())?;
    let parents: Vec<_> = rows
        .iter()
        .filter(|row| row.content.as_deref() == Some(PROMPT))
        .collect();
    ensure!(
        parents.len() == 1,
        "related-work input must be admitted once"
    );
    let parent = parents[0];
    gents_store::identity::request_receipt::verify_request_receipt_signature(parent)?;
    ensure!(
        parent.session_id.as_deref() == Some(session)
            && parent.requester_did.as_deref() == Some(author),
        "parent input scope changed"
    );
    let caller = parent.agent_did.as_deref().context("parent agent")?;
    let children: Vec<_> = rows
        .iter()
        .filter(|row| {
            WORKERS.iter().any(|(_, prompt)| {
                row.content
                    .as_deref()
                    .is_some_and(|text| text.ends_with(prompt))
            })
        })
        .collect();
    ensure!(
        children.len() == 2,
        "two tool calls must admit exactly two related requests: {children:?}"
    );
    let mut sessions = std::collections::BTreeSet::new();
    for child in &children {
        let expected = if fail_history
            && child
                .content
                .as_deref()
                .is_some_and(|text| text.ends_with(WORKERS[1].1))
        {
            gents_protocol::request_lifecycle::RequestLifecycleState::Failed
        } else {
            gents_protocol::request_lifecycle::RequestLifecycleState::Completed
        };
        gents_store::identity::request_receipt::verify_request_receipt_signature(child)?;
        ensure!(
            child.caused_by_parent_request_doc_id == parent.doc_id
                && child.caused_by_parent_request_id.as_deref() == Some(parent.request_id.as_str())
                && child.requester_did.as_deref() == Some(caller)
                && child.admission_signer_did.as_deref() == Some(caller)
                && child.lifecycle_state == Some(expected),
            "related request lost its signed physical ancestry or completion for {}",
            child.request_id
        );
        ensure!(
            child.caused_by_parent_tool_call_doc_id.is_some(),
            "related request has no physical tool cause"
        );
        ensure!(
            child.session_id != parent.session_id,
            "related work reused the parent session"
        );
        ensure!(
            sessions.insert(child.session_id.clone()),
            "two starts reused one session"
        );
    }
    let mut activity = Value::Null;
    if profile_commands {
        let requests: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.content.as_deref() == Some(super::editor_command_output::ACTIVITY_PROMPT)
            })
            .collect();
        let [request] = requests.as_slice() else {
            anyhow::bail!("the command profile must be admitted exactly once");
        };
        activity = super::editor_command_output::verify(access, node, session, request).await?;
    }
    let ui: Value =
        serde_json::from_slice(&std::fs::read(root.join("editor-related-work-ui.json"))?)?;
    ensure!(
        ui["concurrentWorkers"] == 2
            && ui["independentlyObservedCompletion"] == true
            && ui["reloadPreservedRowsAndMarkers"] == true
            && ui["separatePanelVerified"] == true
            && ui["parentDraftPreserved"] == true
            && (!fail_history || ui["failedWorkerObserved"] == true),
        "installed related-work evidence is incomplete"
    );
    if profile_commands {
        ensure!(
            ui["activityLiveOutputObserved"] == true && ui["activityCommandsCollapsed"] == true,
            "installed command-output evidence is incomplete"
        );
    }
    Ok(
        json!({"parentRequest":parent.doc_id,"relatedSessions":sessions,"signedAncestryVerified":true,"activity":activity,"ui":ui}),
    )
}
