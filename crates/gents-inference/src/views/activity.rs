use gents_protocol::document_query::{
    fields::inference_call, filed_under_session, Direction, Filter, Query, Selection,
};
use gents_protocol::usage::TokenUsageColumns;
use gents_protocol::views::View;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct InferenceCallRow {
    pub call_id: String,
    pub call_seq: Option<i64>,
    pub attempt: Option<i64>,
    pub node_did: String,
    pub agent_did: Option<String>,
    pub session_id: Option<String>,
    pub request_id: Option<String>,
    pub request_doc_id: Option<String>,
    pub backend_id: Option<String>,
    pub profile_id: Option<String>,
    pub call_state: String,
    pub call_kind: Option<String>,
    pub model_name: Option<String>,
    pub failure_reason: Option<String>,
    pub provider_limit: Option<String>,
    pub provider_limit_resets_at: Option<String>,
    pub queued_at: Option<String>,
    pub queue_depth_at_enqueue: Option<i64>,
    pub context_accounting_json: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    #[serde(flatten)]
    pub usage: TokenUsageColumns,
}

#[derive(Debug, Clone, Copy)]
pub enum ActivityEdge {
    Started,
    Ended,
}

enum CallFilter {
    All,
    Active,
    CompletedSince(String),
    Activity {
        session_id: String,
        request_doc_id: String,
        edge: ActivityEdge,
    },
    Backend(String),
    Contexts {
        session_id: String,
        request_doc_ids: Vec<String>,
    },
    ContextCall {
        session_id: String,
        request_id: String,
    },
    SessionTargets(String),
    RecentSessionTargets(String),
}

pub struct InferenceCalls {
    node_did: String,
    filter: CallFilter,
    call_id: Option<String>,
    limit: Option<u64>,
    offset: Option<u64>,
}

impl InferenceCalls {
    pub fn new(node_did: impl Into<String>) -> Self {
        Self {
            node_did: node_did.into(),
            filter: CallFilter::All,
            call_id: None,
            limit: None,
            offset: None,
        }
    }

    pub fn active(mut self) -> Self {
        self.filter = CallFilter::Active;
        self
    }

    pub fn completed_since(mut self, since: impl Into<String>) -> Self {
        self.filter = CallFilter::CompletedSince(since.into());
        self
    }

    pub fn latest_activity(
        mut self,
        session_id: impl Into<String>,
        request_doc_id: impl Into<String>,
        edge: ActivityEdge,
    ) -> Self {
        self.filter = CallFilter::Activity {
            session_id: session_id.into(),
            request_doc_id: request_doc_id.into(),
            edge,
        };
        self.limit = Some(1);
        self
    }

    pub fn recent_backend(mut self, backend_id: impl Into<String>) -> Self {
        self.filter = CallFilter::Backend(backend_id.into());
        self
    }

    pub fn contexts(mut self, session_id: impl Into<String>, request_doc_ids: Vec<String>) -> Self {
        self.filter = CallFilter::Contexts {
            session_id: session_id.into(),
            request_doc_ids,
        };
        self
    }

    pub fn context_call(
        mut self,
        session_id: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Self {
        self.filter = CallFilter::ContextCall {
            session_id: session_id.into(),
            request_id: request_id.into(),
        };
        self.limit = Some(2);
        self
    }

    /// Read only the history needed by `project_served_turns`, including failed switches.
    pub fn session_targets(mut self, session_id: impl Into<String>) -> Self {
        self.filter = CallFilter::SessionTargets(session_id.into());
        self
    }

    /// Bounded descending read of the most recent inference target history for
    /// a tip transcript window so live desktop snapshots never scan a session's
    /// full historical inference log.
    pub fn recent_session_targets(mut self, session_id: impl Into<String>, limit: u64) -> Self {
        self.filter = CallFilter::RecentSessionTargets(session_id.into());
        self.limit = Some(limit);
        self
    }

    pub fn call_id(mut self, call_id: impl Into<String>) -> Self {
        self.call_id = Some(call_id.into());
        self
    }

    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }
}

impl View for InferenceCalls {
    type Collection = inference_call::Doc;
    type Row = InferenceCallRow;

    fn query(&self, _reader_did: &str) -> Query<Self::Collection> {
        let mut selection = Selection::new()
            .field(inference_call::CALL_ID)
            .field(inference_call::CALL_SEQ)
            .field(inference_call::ATTEMPT)
            .field(inference_call::NODE_DID)
            .field(inference_call::REQUEST_ID)
            .field(inference_call::REQUEST_DOC_ID)
            .field(inference_call::BACKEND_ID)
            .field(inference_call::PROFILE_ID)
            .field(inference_call::CALL_STATE)
            .field(inference_call::MODEL_NAME)
            .field(inference_call::PROVIDER_LIMIT)
            .field(inference_call::PROVIDER_LIMIT_RESETS_AT)
            .field(inference_call::QUEUED_AT)
            .field(inference_call::STARTED_AT);
        if !matches!(
            self.filter,
            CallFilter::SessionTargets(_) | CallFilter::RecentSessionTargets(_)
        ) {
            selection = selection
                .field(inference_call::AGENT_DID)
                .field(inference_call::SESSION_ID)
                .field(inference_call::CALL_KIND)
                .field(inference_call::FAILURE_REASON)
                .field(inference_call::QUEUE_DEPTH_AT_ENQUEUE)
                .field(inference_call::ENDED_AT)
                .field(inference_call::PROMPT_TOKENS)
                .field(inference_call::COMPLETION_TOKENS)
                .field(inference_call::CACHED_INPUT_TOKENS)
                .field(inference_call::CACHE_CREATION_INPUT_TOKENS)
                .field(inference_call::REASONING_OUTPUT_TOKENS)
                .field(inference_call::PROVIDER_TOTAL_TOKENS)
                .field(inference_call::USAGE_COMPLETENESS);
        }
        if matches!(
            self.filter,
            CallFilter::Contexts { .. } | CallFilter::ContextCall { .. }
        ) {
            selection = selection.field(inference_call::CONTEXT_ACCOUNTING_JSON);
        }
        let mut query =
            Query::select(selection).filter(Filter::eq(inference_call::NODE_DID, &self.node_did));
        query = match &self.filter {
            CallFilter::All => query.order_by(inference_call::CALL_ID, Direction::Asc),
            CallFilter::Active => query
                .filter(Filter::any_of(
                    inference_call::CALL_STATE,
                    ["queued", "running"],
                ))
                .order_by(inference_call::CALL_ID, Direction::Asc),
            CallFilter::CompletedSince(since) => query
                .filter(Filter::any_of(
                    inference_call::CALL_STATE,
                    ["completed", "failed", "cancelled"],
                ))
                .filter(Filter::any_of(
                    inference_call::CALL_KIND,
                    ["inference", "compaction", "scheduled", "oneoff"],
                ))
                .filter(Filter::ge(inference_call::ENDED_AT, since))
                .order_by(inference_call::ENDED_AT, Direction::Desc)
                .order_by(inference_call::CALL_ID, Direction::Desc),
            CallFilter::Activity {
                session_id,
                request_doc_id,
                edge,
            } => {
                let field = match edge {
                    ActivityEdge::Started => inference_call::STARTED_AT,
                    ActivityEdge::Ended => inference_call::ENDED_AT,
                };
                query
                    .filter(Filter::eq(inference_call::REQUEST_DOC_ID, request_doc_id))
                    .filter(filed_under_session(&self.node_did, session_id))
                    .filter(Filter::not_null(field))
                    .order_by(field, Direction::Desc)
                    .order_by(inference_call::CALL_ID, Direction::Desc)
            }
            CallFilter::Backend(backend_id) => query
                .filter(Filter::eq(inference_call::BACKEND_ID, backend_id))
                .order_by(inference_call::QUEUED_AT, Direction::Desc)
                .order_by(inference_call::CALL_ID, Direction::Desc),
            CallFilter::Contexts {
                session_id,
                request_doc_ids,
            } => query
                .filter(filed_under_session(&self.node_did, session_id))
                .filter(Filter::eq(inference_call::CALL_KIND, "inference"))
                .filter(Filter::any_of(
                    inference_call::REQUEST_DOC_ID,
                    request_doc_ids,
                ))
                .order_by(inference_call::QUEUED_AT, Direction::Asc)
                .order_by(inference_call::REQUEST_DOC_ID, Direction::Asc)
                .order_by(inference_call::CALL_SEQ, Direction::Asc)
                .order_by(inference_call::CALL_ID, Direction::Asc),
            CallFilter::ContextCall {
                session_id,
                request_id,
            } => query
                .filter(filed_under_session(&self.node_did, session_id))
                .filter(Filter::eq(inference_call::CALL_KIND, "inference"))
                .filter(Filter::eq(inference_call::REQUEST_ID, request_id))
                .order_by(inference_call::CALL_ID, Direction::Asc),
            CallFilter::SessionTargets(session_id) => query
                .filter(Filter::eq(inference_call::SESSION_ID, session_id))
                .filter(filed_under_session(&self.node_did, session_id))
                .filter(Filter::eq(inference_call::CALL_KIND, "inference"))
                .order_by(inference_call::QUEUED_AT, Direction::Asc)
                .order_by(inference_call::CALL_SEQ, Direction::Asc)
                .order_by(inference_call::CALL_ID, Direction::Asc),
            CallFilter::RecentSessionTargets(session_id) => query
                .filter(Filter::eq(inference_call::SESSION_ID, session_id))
                .filter(filed_under_session(&self.node_did, session_id))
                .filter(Filter::eq(inference_call::CALL_KIND, "inference"))
                .order_by(inference_call::QUEUED_AT, Direction::Desc)
                .order_by(inference_call::CALL_SEQ, Direction::Desc)
                .order_by(inference_call::CALL_ID, Direction::Desc),
        };
        if let Some(call_id) = &self.call_id {
            query = query.filter(Filter::eq(inference_call::CALL_ID, call_id));
        }
        if let Some(limit) = self.limit {
            query = query.limit(limit);
        }
        if let Some(offset) = self.offset {
            query = query.offset(offset);
        }
        query
    }
}

#[cfg(test)]
mod tests {
    use super::InferenceCalls;
    use gents_protocol::views::View;

    #[test]
    fn turn_target_history_omits_usage_and_diagnostics() {
        let targets = InferenceCalls::new("node")
            .session_targets("chat")
            .query("reader")
            .render();
        let activity = InferenceCalls::new("node")
            .active()
            .query("reader")
            .render();
        for field in [
            "prompt_tokens",
            "failure_reason",
            "queue_depth_at_enqueue",
            "ended_at",
        ] {
            assert!(!targets.document.contains(field));
            assert!(activity.document.contains(field));
        }
        for field in [
            "provider_limit_resets_at",
            "request_doc_id",
            "started_at",
            "attempt",
            "profile_id",
            "model_name",
        ] {
            assert!(targets.document.contains(field));
        }
    }

    #[test]
    fn context_accounting_json_is_selected_only_for_context_filters() {
        let non_context = [
            InferenceCalls::new("node"),
            InferenceCalls::new("node").active(),
            InferenceCalls::new("node").completed_since("2026-01-01T00:00:00Z"),
            InferenceCalls::new("node").recent_backend("backend-a"),
        ];
        for view in non_context {
            let rendered = view.query("reader").render();
            assert!(
                !rendered.document.contains("context_accounting_json"),
                "unexpected context_accounting_json in {}",
                rendered.document
            );
        }
        for view in [
            InferenceCalls::new("node").contexts("session", vec!["req-doc-1".to_owned()]),
            InferenceCalls::new("node").context_call("session", "req-1"),
        ] {
            let rendered = view.query("reader").render();
            assert!(
                rendered.document.contains("context_accounting_json"),
                "missing context_accounting_json in {}",
                rendered.document
            );
        }
    }
}
