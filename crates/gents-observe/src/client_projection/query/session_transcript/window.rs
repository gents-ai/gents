use super::{
    AgentToolCallRow, ConfigAccess, MessageRows, MessageSequences, Result, SequenceRange,
    ToolCallRows, ToolSequences,
};
use gents_inference::views::activity::{InferenceCallRow, InferenceCalls};
use gents_inference::views::profiles::{ProfileList, ProfileRow};
use gents_session::views::transcript::MessageRow;

pub(super) fn require_sequences(has_missing: bool) -> Result<()> {
    anyhow::ensure!(!has_missing, "session transcript contains legacy tool calls without a message sequence; bounded pagination cannot represent that schema state losslessly");
    Ok(())
}

pub(super) struct WindowReads {
    pub(super) queries: u64,
    pub(super) rows: usize,
    tip_floor: Option<i64>,
    node: String,
    session: String,
    bounded_tip: bool,
    calls: InferenceCalls,
    profiles: ProfileList,
}

/// Maximum recent inference calls scanned per live tip transcript snapshot
/// before widening to full session history if a single page exceeds it.
const MAX_TIP_SESSION_TARGET_CALLS: u64 = 256;

impl WindowReads {
    pub(super) fn new(node: &str, session: &str, bounded_tip: bool) -> Self {
        let calls = if bounded_tip {
            InferenceCalls::new(node).recent_session_targets(session, MAX_TIP_SESSION_TARGET_CALLS)
        } else {
            InferenceCalls::new(node).session_targets(session)
        };
        Self {
            queries: 0,
            rows: 0,
            tip_floor: None,
            node: node.to_owned(),
            session: session.to_owned(),
            bounded_tip,
            calls,
            profiles: ProfileList::new(node),
        }
    }

    fn tip_targets_need_widening(
        &self,
        headers: &[MessageRow],
        limit: usize,
        inference: &[InferenceCallRow],
    ) -> bool {
        if !self.bounded_tip || (inference.len() as u64) < MAX_TIP_SESSION_TARGET_CALLS {
            return false;
        }
        let page_request_ids: rapidhash::RapidHashSet<&str> = headers
            .iter()
            .take(limit)
            .filter_map(|row| row.message.request_doc_id.as_deref())
            .collect();
        if page_request_ids.is_empty() {
            return false;
        }
        // `inference` is ordered newest-first (`DESC`); the oldest returned
        // row must precede the page's requests so every displayed turn AND the
        // prior turn needed for target-switch notices are present.
        let oldest_call_request = inference
            .last()
            .and_then(|call| call.request_doc_id.as_deref());
        oldest_call_request.is_some_and(|oldest| page_request_ids.contains(oldest))
            || !page_request_ids.iter().all(|req_id| {
                inference
                    .iter()
                    .any(|call| call.request_doc_id.as_deref() == Some(*req_id))
            })
    }

    async fn maybe_widen_inference(
        &mut self,
        access: &ConfigAccess,
        headers: &[MessageRow],
        limit: usize,
        inference: Vec<InferenceCallRow>,
    ) -> Result<Vec<InferenceCallRow>> {
        if !self.tip_targets_need_widening(headers, limit, &inference) {
            return Ok(inference);
        }
        let full = access
            .read_view(&InferenceCalls::new(&self.node).session_targets(&self.session))
            .await?;
        self.queries += 1;
        self.rows += full.len();
        Ok(full)
    }

    // A compact tip has no cursor to start the sequence index. The first
    // deferred sequence is only a hint, never evidence for the page.
    pub(super) async fn probe_tip(
        &mut self,
        access: &ConfigAccess,
        messages: &MessageRows,
        limit: usize,
    ) -> Result<()> {
        let mut probe = messages.clone();
        probe.offset = Some(limit as u64);
        probe.limit = Some(1);
        let rows = access.read_view(&MessageSequences(probe)).await?;
        self.queries += 1;
        self.rows += rows.len();
        self.tip_floor = rows.first().and_then(|row| row.sequence);
        Ok(())
    }

    pub(super) async fn pair(
        &mut self,
        access: &ConfigAccess,
        messages: &MessageRows,
        tools: &ToolCallRows,
        limit: usize,
    ) -> Result<(
        Vec<MessageRow>,
        Vec<AgentToolCallRow>,
        Vec<InferenceCallRow>,
        Vec<ProfileRow>,
    )> {
        if let Some(floor) = self.tip_floor {
            let mut recent = tools.clone();
            recent.sequence = SequenceRange::After(floor);
            let mut legacy = tools.clone();
            legacy.sequence = SequenceRange::Missing;
            legacy.limit = Some(1);
            let (headers, calls, missing, inference, profiles) = access
                .read_views(&(
                    messages,
                    recent,
                    ToolSequences(legacy),
                    &self.calls,
                    &self.profiles,
                ))
                .await?;
            self.queries += 1;
            self.rows +=
                headers.len() + calls.len() + missing.len() + inference.len() + profiles.len();
            // Null sorts last on a descending scan, so a bounded fallback
            // cannot prove the absence of a legacy row already observed.
            require_sequences(!missing.is_empty())?;
            // A newer cut only discards more calls. A receding or absent cut
            // requires the original paired read.
            let cut = headers
                .get(limit)
                .map(|row| i64::from(row.message.sequence));
            if cut.is_some_and(|sequence| sequence >= floor) {
                let inference = self
                    .maybe_widen_inference(access, &headers, limit, inference)
                    .await?;
                return Ok((headers, calls, inference, profiles));
            }
            self.tip_floor = None;
        }
        let (headers, calls, inference, profiles) = access
            .read_views(&(messages, tools, &self.calls, &self.profiles))
            .await?;
        self.queries += 1;
        self.rows += headers.len() + calls.len() + inference.len() + profiles.len();
        let inference = self
            .maybe_widen_inference(access, &headers, limit, inference)
            .await?;
        Ok((headers, calls, inference, profiles))
    }
}

#[cfg(test)]
#[nuclei::test]
async fn receding_tip_discards_both_halves_of_the_narrow_read() {
    use super::scoped_session;
    use gents_protocol::document_query::Direction;
    use std::sync::Arc;

    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    let access = ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did().unwrap().parse().unwrap(),
    );
    let scope = scoped_session("moving", Some("node"), None).unwrap();
    let mut messages = MessageRows::new(scope.clone());
    messages.direction = Direction::Desc;
    messages.limit = Some(2);
    let mut tools = ToolCallRows::new(scope);
    tools.direction = Direction::Desc;
    tools.limit = Some(9);
    let headers = (1..=3).map(|n| format!(r#"m{n}: create_AgentMessage(input: {{
        node_did:"node", session_id:"moving", message_key:"m{n}", sequence:{n},
        request_doc_id:"request", publication:{{kind:"request_execution", execution_generation:"g"}},
        role:"assistant", outcome:"complete", blocks:[], created_at:"2026-10-03T00:00:00Z"
    }}) {{ _docID }}"#)).collect::<Vec<_>>().join("\n");
    ConfigAccess::write_local(
        &node,
        "test.moving_tip",
        &gents_store::test_support::filed_rows(
            &node,
            &format!(
                r#"mutation {{
        {headers}
        create_AgentToolCall(input:{{node_did:"node", session_id:"moving", tool_call_key:"call",
            message_sequence:2, tool_name:"tool", tool_call_id:"call"}}) {{ _docID }}
    }}"#
            ),
        )
        .await,
    )
    .await
    .unwrap();
    let mut reads = WindowReads::new("node", "moving", true);
    reads.probe_tip(&access, &messages, 1).await.unwrap();
    assert_eq!(reads.tip_floor, Some(2));
    ConfigAccess::write_local(
        &node,
        "test.recede_tip",
        r#"mutation {
        delete_AgentMessage(filter:{message_key:{_eq:"m3"}}) { _docID }
    }"#,
    )
    .await
    .unwrap();
    let (headers, calls, _, _) = reads.pair(&access, &messages, &tools, 1).await.unwrap();
    assert_eq!(headers[0].message.sequence, 2);
    assert_eq!(headers[1].message.sequence, 1);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].message_sequence, Some(2));
    assert_eq!(reads.queries, 3);
    assert_eq!(reads.rows, 6);
}
