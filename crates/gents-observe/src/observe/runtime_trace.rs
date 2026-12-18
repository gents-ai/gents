use gents_protocol::row::AgentRequest;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestTraceAttrs {
    pub request_doc_id: String,
    pub request_id: String,
    pub node_did: String,
    pub session_id: String,
    pub requested_agent_did: String,
    pub execution_origin: String,
    pub deadline_at: String,
    pub has_deadline: bool,
    pub request_hop: u32,
    pub parent_request_id: String,
    pub parent_tool_call_id: String,
    pub selected_skill_count: usize,
    pub workspace_cwd_set: bool,
}

impl RequestTraceAttrs {
    pub fn from_request(request: &AgentRequest) -> Self {
        Self {
            request_doc_id: request.doc_id.clone(),
            request_id: request.request_id.clone(),
            node_did: request.node_did.clone(),
            session_id: request.session_id.clone(),
            requested_agent_did: request.agent_did.clone(),
            execution_origin: clean_optional(request.execution_origin.as_deref()),
            deadline_at: clean_optional(request.deadline.as_deref()),
            has_deadline: request
                .deadline
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
            request_hop: request.request_hop,
            parent_request_id: clean_optional(request.caused_by_parent_request_id.as_deref()),
            parent_tool_call_id: clean_optional(request.caused_by_parent_tool_call_id.as_deref()),
            selected_skill_count: request.input.selected_skill_ids.len(),
            workspace_cwd_set: request
                .input
                .cwd
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
        }
    }
}

pub fn record_current_request_outcome(outcome: &'static str) {
    tracing::Span::current().record("request_outcome", outcome);
}

pub fn record_current_claim_outcome(outcome: &'static str) {
    tracing::Span::current().record("claim_outcome", outcome);
}

pub fn record_current_failure_class(error: &anyhow::Error) {
    let error_text = error.to_string();
    let failure_class = crate::observe::trace_export::analyze_request_failure(Some(&error_text))
        .map(|class| class.as_str())
        .unwrap_or("external");
    tracing::Span::current().record("failure_class", failure_class);
}

fn clean_optional(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(input: gents_protocol::request_input::RequestInput) -> AgentRequest {
        AgentRequest {
            retry_parent_request_doc_id: None,
            purpose: gents_protocol::request_admission::RequestPurpose::Normal,
            doc_id: "doc-1".to_string(),
            request_id: "req-1".to_string(),
            node_did: "did:key:agent".to_string(),
            requester_did: None,
            agent_did: "behavior-a".to_string(),
            session_id: "session-1".to_string(),
            content: "do not put this in telemetry".to_string(),
            max_total_tokens: None,
            max_turns: None,
            input,
            execution_origin: Some("interactive".to_string()),
            created_at: "2026-06-04T00:00:00Z".to_string(),
            deadline: Some("2026-06-04T00:05:00Z".to_string()),
            execution_generation: None,
            execution_lease_expires_at: None,
            execution_lease_secs: None,
            request_hop: 1,
            interrupt_generation: None,
            caused_by_parent_request_id: Some("parent-req".to_string()),
            caused_by_parent_request_doc_id: Some("parent-req-doc".to_string()),
            caused_by_parent_tool_call_id: Some("parent-tool".to_string()),
            caused_by_parent_tool_call_doc_id: Some("parent-tool-doc".to_string()),
            caused_by_trigger_id: None,
            caused_by_trigger_kind: None,
            caused_by_source_doc_id: None,
            caused_by_correlation: None,
            caused_by_trigger_context: None,
            workspace_id: None,
            workspace_owner_node_did: None,
            workspace_authority: None,
            workspace_seal_hash: None,
            executed_model_name: None,
            executed_reasoning_effort: None,
            executed_service_tier: None,
            executed_inference_profile_id: None,
            executed_runtime_generation: None,
        }
    }

    #[test]
    fn request_trace_attrs_summarize_input_without_payloads() {
        let attrs = RequestTraceAttrs::from_request(&request(
            gents_protocol::request_input::RequestInput {
                selected_skill_ids: vec!["rust".into(), "ops".into()],
                cwd: Some("/private/workspace".into()),
                ..Default::default()
            },
        ));
        let trace = format!("{attrs:?}");
        assert!(!trace.contains("/private/workspace"));
        assert!(!trace.contains("do not put this in telemetry"));

        assert_eq!(attrs.request_doc_id, "doc-1");
        assert_eq!(attrs.request_id, "req-1");
        assert_eq!(attrs.node_did, "did:key:agent");
        assert_eq!(attrs.session_id, "session-1");
        assert_eq!(attrs.selected_skill_count, 2);
        assert!(attrs.workspace_cwd_set);
        assert_eq!(attrs.parent_request_id, "parent-req");
        assert_eq!(attrs.parent_tool_call_id, "parent-tool");
    }
}
