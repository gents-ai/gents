use std::collections::VecDeque;

use gents_session::usage::{LastRequestContextSnapshot, SessionContextDetails};
use nuclei::sync::Mutex;

use super::ClientRuntime;
use gents_store::config_client::ConfigAccess;

const MAX_CACHED_CALLS: usize = 64;

#[derive(PartialEq, Eq)]
struct ContextDetailsKey {
    node_did: String,
    requester_did: Option<String>,
    session_id: String,
    request_id: String,
    request_doc_id: String,
    call_id: String,
    turn_index: usize,
    attempt: u32,
}

#[derive(Default)]
pub(super) struct ContextDetailsCache {
    entries: Mutex<VecDeque<(ContextDetailsKey, SessionContextDetails)>>,
}

impl ClientRuntime {
    /// The caller must first read the selected call through the current authorized
    /// session scope. Captures are immutable per call; only successful numerical
    /// breakdowns are cached, so missing replicas or denied reads can be retried.
    pub async fn session_context_details(
        &self,
        access: &ConfigAccess,
        node_did: &str,
        requester_did: Option<&str>,
        session_id: &str,
        request_doc_id: &str,
        context: &LastRequestContextSnapshot,
    ) -> anyhow::Result<Option<SessionContextDetails>> {
        let key = ContextDetailsKey {
            node_did: node_did.into(),
            requester_did: requester_did.map(str::to_owned),
            session_id: session_id.into(),
            request_id: context.request_id.clone(),
            request_doc_id: request_doc_id.into(),
            call_id: context.call_id.clone(),
            turn_index: context.accounting.turn_index,
            attempt: context.accounting.attempt,
        };
        {
            let mut entries = self.context_details.entries.lock().await;
            if let Some(index) = entries.iter().position(|(cached, _)| cached == &key) {
                let entry = entries.remove(index).expect("located cache entry");
                let details = entry.1.clone();
                entries.push_back(entry);
                return Ok(Some(details));
            }
        }
        let details = gents_session::usage::load_session_context_details(
            access,
            node_did,
            requester_did,
            session_id,
            context,
        )
        .await?;
        if let Some(details) = &details {
            let mut entries = self.context_details.entries.lock().await;
            entries.retain(|(cached, _)| cached != &key);
            if entries.len() == MAX_CACHED_CALLS {
                entries.pop_front();
            }
            entries.push_back((key, details.clone()));
        }
        Ok(details)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use gents_store::client_journal::paths::DesktopPaths;

    use crate::client_test_support::mock_server::{
        matchers::{body_string_contains, method},
        Mock, MockServer, ResponseTemplate,
    };
    use serde_json::json;

    fn fixture() -> (serde_json::Value, LastRequestContextSnapshot) {
        let body = json!({"messages":[{"role":"user","content":"Hello"}]});
        let tokens = serde_json::to_vec(&body["messages"]).unwrap().len() / 4;
        let accounting = serde_json::from_value(json!({
            "accounting_version":gents_protocol::rendered_request::CONTEXT_ACCOUNTING_VERSION,
            "history_stubbing":{"stubbed_results":0,"original_bytes":0,"stub_bytes":0},
            "turn_index":0, "attempt":0, "estimator":"openai_chat_wire_json_bytes_div_4_v1",
            "components":{"messages":tokens,"documents":0,"tool_schemas":0,"additional_parameters":0,"output_schema":0},
            "estimated_input_tokens":tokens, "context_window":10000,
            "compaction_threshold_basis_points":7500,"compaction_threshold_tokens":7500,
            "compaction_reason":"below_threshold"
        })).unwrap();
        (
            body,
            LastRequestContextSnapshot {
                request_id: "request".into(),
                call_id: "call".into(),
                call_sequence: 1,
                queued_at: None,
                accounting,
            },
        )
    }

    async fn mounts(server: &MockServer, body: &serde_json::Value, present: bool, expected: u64) {
        Mock::given(method("POST"))
            .and(body_string_contains("AgentRequest("))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"data":{"AgentRequest":[{"_docID":"physical-request"}]}}),
                ),
            )
            .expect(expected)
            .mount(server)
            .await;
        let payload = body.to_string();
        let captures = if present {
            let stored = gents_inference::rendered_request::encoding::single_block_container(
                "block-0", "witness", &payload,
            )
            .unwrap();
            json!([{
                "capture_version":gents_protocol::rendered_request::CAPTURE_VERSION,
                "source":"openai_chat_completions",
                "request_json":stored,"provenance_json":json!({"admission":{"call_id":"call"}}).to_string()
            }])
        } else {
            json!([])
        };
        if present {
            Mock::given(method("POST"))
                .and(body_string_contains("RenderedRequestBlock("))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{
                    "RenderedRequestBlock":[{"_docID":"block-0","payload":payload,"byte_len":payload.len()}]
                }})))
                .expect(1)
                .mount(server)
                .await;
            Mock::given(method("POST"))
                .and(body_string_contains("_commits("))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    json!({"data":{"w0":[{"cid":"witness","height":1,"fieldName":"payload"}]}}),
                ))
                .expect(1)
                .mount(server)
                .await;
        }
        Mock::given(method("POST"))
            .and(body_string_contains("RenderedRequest("))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"RenderedRequest":captures}})),
            )
            .expect(expected)
            .mount(server)
            .await;
    }

    #[nuclei::test]
    async fn context_details_cache_retries_missing_captures_and_reuses_only_the_same_call() {
        let directory = tempfile::tempdir().unwrap();
        let core = std::sync::Arc::new(
            ClientRuntime::start_with_paths_and_options(
                DesktopPaths::from_root(directory.path()),
                crate::client_test_support::file_journal_options(),
            )
            .await
            .unwrap(),
        );
        let server = MockServer::start().await;
        let access = ConfigAccess::graphql(server.uri());
        let (body, mut context) = fixture();

        let mut unsupported = context.clone();
        unsupported.accounting.estimator = "unsupported".into();
        assert!(core
            .session_context_details(
                &access,
                "node",
                None,
                "session",
                "physical-request",
                &unsupported
            )
            .await
            .unwrap()
            .is_none());
        assert!(server.received_requests().await.unwrap().is_empty());

        // A missing capture is not cached, so the next read fetches once replicated.
        mounts(&server, &body, false, 1).await;
        assert!(core
            .session_context_details(
                &access,
                "node",
                None,
                "session",
                "physical-request",
                &context
            )
            .await
            .unwrap()
            .is_none());
        server.verify().await;
        server.reset().await;

        mounts(&server, &body, true, 2).await;
        let first = core
            .session_context_details(
                &access,
                "node",
                None,
                "session",
                "physical-request",
                &context,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            core.session_context_details(
                &access,
                "node",
                None,
                "session",
                "physical-request",
                &context
            )
            .await
            .unwrap(),
            Some(first)
        );
        context.call_id = "different-call".into();
        assert!(core
            .session_context_details(
                &access,
                "node",
                None,
                "session",
                "physical-request",
                &context
            )
            .await
            .unwrap()
            .is_none());
        core.shutdown().await.unwrap();
        server.verify().await;
    }
}
