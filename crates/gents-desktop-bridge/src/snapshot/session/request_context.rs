use super::*;

/// Read one immutable call after checking its physical request against the selected session.
pub async fn load_session_context_details(
    core: &ClientRuntime,
    access: &ConfigAccess,
    node_did: &str,
    requester_did: Option<&str>,
    session_id: &str,
    request_id: &str,
    call_id: &str,
) -> anyhow::Result<Option<gents_tools::native::SessionContextDetails>> {
    let calls = access
        .read_view(
            &gents_inference::views::activity::InferenceCalls::new(node_did)
                .context_call(request_id)
                .call_id(call_id),
        )
        .await?;
    let [row] = calls.as_slice() else {
        return Ok(None);
    };
    let row = serde_json::to_value(row)?;
    if !has_context_accounting(&row) {
        return Ok(None);
    }
    let Some(context) = decode_request_context_row(&row)? else {
        return Ok(None);
    };
    let Some(physical_id) = context.request_doc_id.as_deref() else {
        return Ok(None);
    };
    let scope =
        gents_session::views::transcript::Scope::Session(gents_protocol::session::SessionScope {
            node_did: node_did.to_owned(),
            session_id: session_id.to_owned(),
            requester_did: requester_did.map(str::to_owned),
        });
    let owners = access
        .read_view(
            &gents_session::views::requests::RequestRows::new(scope)
                .public()
                .doc_ids(vec![physical_id.to_owned()])
                .request_ids(vec![request_id.to_owned()])
                .limit(2),
        )
        .await?;
    if owners.len() != 1 {
        return Ok(None);
    }
    core.session_context_details(
        access,
        node_did,
        requester_did,
        session_id,
        physical_id,
        &gents_tools::native::LastRequestContextSnapshot {
            request_id: context.request_id.clone(),
            call_id: context.call_id.clone(),
            call_sequence: context.call_sequence,
            queued_at: context.queued_at.clone(),
            accounting: context.accounting,
        },
    )
    .await
}

pub(super) async fn load_latest_session_request_context(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    requester_did: Option<&str>,
    session_id: &str,
) -> anyhow::Result<Option<LoadedRequestContext>> {
    let rows = gents_tools::native::load_latest_session_context_calls(
        access,
        node_did,
        requester_did,
        session_id,
    )
    .await?;
    decode_latest_request_context(&rows)
}

#[derive(Default)]
pub(super) struct RequestContextHistory {
    pub(super) entries: Vec<LoadedRequestContext>,
    pub(super) request_starts: RapidHashMap<String, i64>,
}

/// `request_doc_ids` come from the scoped transcript page, so each one has a
/// canonical message anchor and needs no second AgentRequest scope check.
pub(super) async fn load_session_request_context_history(
    access: &dyn gents_store::config_client::ConfigRead,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_ids: &[String],
) -> anyhow::Result<RequestContextHistory> {
    if request_doc_ids.is_empty() {
        return Ok(RequestContextHistory::default());
    }
    let scope =
        gents_session::views::transcript::Scope::Session(gents_protocol::session::SessionScope {
            node_did: node_did.to_owned(),
            session_id: session_id.to_owned(),
            requester_did: requester_did.map(str::to_owned),
        });
    let mut messages = gents_session::views::transcript::MessageRows::new(scope);
    messages.request_doc_ids = Some(request_doc_ids.to_vec());
    let calls = gents_inference::views::activity::InferenceCalls::new(node_did)
        .contexts(request_doc_ids.to_vec());
    let (messages, calls) = gents_store::views::read_views(
        access,
        &(
            gents_session::views::transcript::MessageIdentities(messages),
            calls,
        ),
    )
    .await?;
    let mut anchors = RapidHashMap::<String, i64>::new();
    for row in messages {
        let (Some(doc_id), Some(sequence)) = (row.request_doc_id, row.sequence) else {
            anyhow::bail!("page AgentMessage row has no request anchor");
        };
        anchors
            .entry(doc_id)
            .and_modify(|current| *current = (*current).min(sequence))
            .or_insert(sequence);
    }
    let entries = calls
        .into_iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .filter(|row| has_context_accounting(row))
        .filter_map(|row| {
            let mut context = match decode_request_context_row(row) {
                Ok(context) => context?,
                Err(error) => return Some(Err(error)),
            };
            context.anchor_sequence = context
                .request_doc_id
                .as_deref()
                .and_then(|doc_id| anchors.get(doc_id).copied());
            Some(Ok(context))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(RequestContextHistory {
        entries,
        request_starts: anchors,
    })
}

#[derive(Debug, Clone, serde::Deserialize)]
pub(super) struct ReductionSummaryRow {
    #[serde(default)]
    pub(super) reduction_key: Option<String>,
    #[serde(default)]
    pub(super) source_boundary_json: Option<String>,
    #[serde(default)]
    pub(super) summary: Option<String>,
    #[serde(default)]
    pub(super) messages_compacted: Option<i64>,
    #[serde(default)]
    pub(super) original_tokens: Option<i64>,
    #[serde(default)]
    pub(super) compacted_tokens: Option<i64>,
    #[serde(default)]
    pub(super) created_at: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct ReductionSummaryView(pub(super) gents_session::views::reductions::ReductionRows);

impl gents_protocol::views::View for ReductionSummaryView {
    type Collection = gents_protocol::document_query::fields::provider_context_reduction::Doc;
    type Row = ReductionSummaryRow;

    fn query(&self, reader_did: &str) -> gents_protocol::document_query::Query<Self::Collection> {
        use gents_protocol::document_query::{
            fields::provider_context_reduction as reduction, Selection,
        };
        self.0.query(reader_did).select_fields(
            Selection::new()
                .field(reduction::REDUCTION_KEY)
                .field(reduction::REQUEST_DOC_ID)
                .field(reduction::SOURCE_BOUNDARY_JSON)
                .field(reduction::SUMMARY)
                .field(reduction::MESSAGES_COMPACTED)
                .field(reduction::ORIGINAL_TOKENS)
                .field(reduction::COMPACTED_TOKENS)
                .field(reduction::CREATED_AT),
        )
    }
}

fn compaction_summary_selection() -> gents_protocol::document_query::Selection<
    gents_protocol::document_query::fields::compaction_entry::Doc,
> {
    use gents_protocol::document_query::{fields::compaction_entry as compaction, Selection};
    Selection::new()
        .field(compaction::COMPACTION_KEY)
        .field(compaction::SESSION_ID)
        .field(compaction::REQUESTER_DID)
        .field(compaction::REQUEST_DOC_ID)
        .field(compaction::SEQUENCE)
        .field(compaction::SUMMARY)
        .field(compaction::FILES_READ)
        .field(compaction::FILES_MODIFIED)
        .field(compaction::MESSAGES_COMPACTED)
        .field(compaction::COMPACTED_THROUGH_SEQUENCE)
        .field(compaction::ORIGINAL_TOKENS)
        .field(compaction::COMPACTED_TOKENS)
        .field(compaction::CREATED_AT)
}

#[derive(Debug, Clone)]
pub(super) struct CompactionSummaryView(
    pub(super) gents_session::views::transcript::CompactionRows,
);

impl gents_protocol::views::View for CompactionSummaryView {
    type Collection = gents_protocol::document_query::fields::compaction_entry::Doc;
    type Row = gents_protocol::row::CompactionEntryRow;

    fn query(&self, reader_did: &str) -> gents_protocol::document_query::Query<Self::Collection> {
        self.0
            .query(reader_did)
            .select_fields(compaction_summary_selection())
    }
}

#[derive(Debug, Clone)]
pub(super) struct PageCompactionRows {
    pub(super) inner: gents_session::views::transcript::CompactionRows,
    pub(super) request_doc_ids: Vec<String>,
    pub(super) min_sequence: i64,
    pub(super) max_sequence: i64,
}

impl gents_protocol::views::View for PageCompactionRows {
    type Collection = gents_protocol::document_query::fields::compaction_entry::Doc;
    type Row = gents_protocol::row::CompactionEntryRow;

    fn query(&self, reader_did: &str) -> gents_protocol::document_query::Query<Self::Collection> {
        use gents_protocol::document_query::{fields::compaction_entry as compaction, Filter};
        let without_request = Filter::any([
            Filter::is_null(compaction::REQUEST_DOC_ID),
            Filter::eq(compaction::REQUEST_DOC_ID, ""),
        ]);
        let seq_range = Filter::ge(compaction::COMPACTED_THROUGH_SEQUENCE, self.min_sequence).and(
            Filter::le(compaction::COMPACTED_THROUGH_SEQUENCE, self.max_sequence),
        );
        let fork_in_range = without_request.and(seq_range);
        let page_filter = if self.request_doc_ids.is_empty() {
            fork_in_range
        } else {
            Filter::any([
                Filter::any_of(compaction::REQUEST_DOC_ID, &self.request_doc_ids),
                fork_in_range,
            ])
        };
        self.inner
            .query(reader_did)
            .select_fields(compaction_summary_selection())
            .filter(page_filter)
    }
}

fn session_scope(
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> anyhow::Result<gents_session::views::transcript::Scope> {
    let node_did = node_did.trim();
    let session_id = session_id.trim();
    anyhow::ensure!(
        !session_id.is_empty(),
        "session compactions require a session id"
    );
    anyhow::ensure!(
        !node_did.is_empty(),
        "session compactions require a node DID"
    );
    Ok(gents_session::views::transcript::Scope::Session(
        gents_protocol::session::SessionScope {
            node_did: node_did.to_owned(),
            session_id: session_id.to_owned(),
            requester_did: requester_did.map(str::to_owned),
        },
    ))
}

pub(super) async fn load_session_compactions_and_reductions(
    access: &dyn gents_store::config_client::ConfigRead,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> anyhow::Result<(
    Vec<gents_protocol::row::CompactionEntryRow>,
    Vec<LoadedReduction>,
)> {
    let scope = session_scope(node_did, session_id, requester_did)?;
    let (compactions, reductions) = gents_store::views::read_views(
        access,
        &(
            CompactionSummaryView(gents_session::views::transcript::CompactionRows::new(
                scope.clone(),
            )),
            ReductionSummaryView(gents_session::views::reductions::ReductionRows::new(scope)),
        ),
    )
    .await?;
    let reductions = reductions
        .into_iter()
        .map(decode_reduction_summary_row)
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok((compactions, reductions))
}

pub(super) async fn load_page_compactions_and_reductions(
    access: &dyn gents_store::config_client::ConfigRead,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_ids: &[String],
    min_sequence: i64,
    max_sequence: i64,
) -> anyhow::Result<(
    Vec<gents_protocol::row::CompactionEntryRow>,
    Vec<LoadedReduction>,
)> {
    let scope = session_scope(node_did, session_id, requester_did)?;
    let (compactions, reductions) = gents_store::views::read_views(
        access,
        &(
            PageCompactionRows {
                inner: gents_session::views::transcript::CompactionRows::new(scope.clone()),
                request_doc_ids: request_doc_ids.to_vec(),
                min_sequence,
                max_sequence,
            },
            ReductionSummaryView(gents_session::views::reductions::ReductionRows::new(scope)),
        ),
    )
    .await?;
    let reductions = reductions
        .into_iter()
        .map(decode_reduction_summary_row)
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok((compactions, reductions))
}

/// Requests whose first message one placement query reads; each is a
/// top-level selection, and DefraDB bounds a query level's width.
const REQUEST_STARTS_PER_QUERY: usize = 32;

/// Where each start-of-request compaction happened: the first message of the
/// request it ran for, by compaction key. A compaction whose request is
/// unknown (a fork's copy has none) or has no messages here is left out.
pub(super) async fn load_compaction_request_starts(
    access: &dyn gents_store::config_client::ConfigRead,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    entries: &[gents_protocol::row::CompactionEntryRow],
) -> anyhow::Result<RapidHashMap<String, i64>> {
    let requests = entries
        .iter()
        .filter_map(|entry| entry.request_doc_id.as_deref())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut starts = RapidHashMap::<&str, i64>::new();
    for chunk in requests.chunks(REQUEST_STARTS_PER_QUERY) {
        let views = chunk
            .iter()
            .map(|doc_id| {
                let mut view = gents_session::views::transcript::MessageRows::new(
                    gents_session::views::transcript::Scope::Session(
                        gents_protocol::session::SessionScope {
                            node_did: node_did.to_owned(),
                            session_id: session_id.to_owned(),
                            requester_did: requester_did.map(str::to_owned),
                        },
                    ),
                );
                view.request_doc_ids = Some(vec![(*doc_id).to_owned()]);
                view.limit = Some(1);
                gents_session::views::transcript::MessageIdentities(view)
            })
            .collect::<Vec<_>>();
        let pages = gents_store::views::read_views(access, &views).await?;
        for (doc_id, page) in chunk.iter().zip(pages) {
            if let Some(sequence) = page
                .first()
                .filter(|row| row.request_doc_id.as_deref() == Some(*doc_id))
                .and_then(|row| row.sequence)
            {
                starts.insert(*doc_id, sequence);
            }
        }
    }
    Ok(entries
        .iter()
        .filter_map(|entry| {
            let start = *starts.get(entry.request_doc_id.as_deref()?)?;
            Some((entry.compaction_key.clone(), start))
        })
        .collect())
}

fn decode_reduction_summary_row(row: ReductionSummaryRow) -> anyhow::Result<LoadedReduction> {
    let reduction_key = row
        .reduction_key
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("ProviderContextReduction row has no reduction_key"))?;
    let anchor_sequence = row
        .source_boundary_json
        .as_deref()
        .and_then(|json| {
            serde_json::from_str::<gents_protocol::transcript::SourceBoundary>(json).ok()
        })
        .and_then(|boundary| boundary.canonical_through)
        .map(|fact| fact.sequence);
    Ok(LoadedReduction {
        reduction_key,
        anchor_sequence,
        summary: row.summary,
        messages_compacted: row.messages_compacted,
        original_tokens: row.original_tokens,
        compacted_tokens: row.compacted_tokens,
        created_at: row.created_at,
    })
}

fn has_context_accounting(row: &serde_json::Value) -> bool {
    row.get("context_accounting_json")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
}

pub(super) fn decode_latest_request_context(
    rows: &[serde_json::Value],
) -> anyhow::Result<Option<LoadedRequestContext>> {
    rows.iter()
        .filter(|row| has_context_accounting(row))
        .max_by(|left, right| {
            left.get("queued_at")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .cmp(
                    right
                        .get("queued_at")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                )
                .then_with(|| {
                    left.get("call_seq")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or_default()
                        .cmp(
                            &right
                                .get("call_seq")
                                .and_then(serde_json::Value::as_i64)
                                .unwrap_or_default(),
                        )
                })
                .then_with(|| {
                    left.get("call_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .cmp(
                            right
                                .get("call_id")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default(),
                        )
                })
        })
        .map(decode_request_context_row)
        .transpose()
        .map(Option::flatten)
}

/// The row's request context, or none when its accounting is of a version
/// this reader does not know.
fn decode_request_context_row(
    row: &serde_json::Value,
) -> anyhow::Result<Option<LoadedRequestContext>> {
    let required_string = |field: &str| {
        row.get(field)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("InferenceCall accounting row has no {field}"))
    };
    let encoded = required_string("context_accounting_json")?;
    let Some(accounting) = gents_protocol::rendered_request::ContextAccounting::parse(&encoded)
        .map_err(|error| anyhow::anyhow!("decoding context_accounting_json: {error}"))?
        .current()
    else {
        return Ok(None);
    };
    Ok(Some(LoadedRequestContext {
        request_id: required_string("request_id")?,
        request_doc_id: required_string("request_doc_id").ok(),
        anchor_sequence: None,
        call_id: required_string("call_id")?,
        call_sequence: row
            .get("call_seq")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| anyhow::anyhow!("InferenceCall accounting row has no call_seq"))?,
        queued_at: row
            .get("queued_at")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        accounting,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn context_history_propagates_explicit_database_denial() {
        use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "errors": [{"message":"opaque", "extensions":{"code":"PERMISSION_DENIED"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let reader = tokio::task::spawn_blocking(|| {
            gents_store::test_support::test_identity("context-history-reader")
        })
        .await
        .unwrap();
        let access = ConfigAccess::Graphql(
            gents_store::config_client::GraphqlEndpoint::with_authenticated_delegation(
                format!("{}/api/v0/graphql", server.uri()),
                "Bearer fixture",
                gents_store::identity::NodeIdentity::did(&reader)
                    .parse()
                    .unwrap(),
            )
            .unwrap(),
        );
        let mut items = Vec::new();
        let result =
            attach_context_history_rows(&access, "session", "node", None, &[], &mut items).await;
        let Err(error) = result else {
            panic!("explicit denial must be returned");
        };
        assert!(error.permission_denied());
    }

    #[tokio::test]
    async fn context_details_reject_foreign_physical_requests_before_reading_capture() {
        use gents_store::client_journal::paths::DesktopPaths;
        use gents_store::test_support::wire_database::WireDatabase;
        let directory = tempfile::tempdir().unwrap();
        let core = std::sync::Arc::new(
            ClientRuntime::start_with_paths_and_options(
                DesktopPaths::from_root(directory.path()),
                crate::client_test_support::file_journal_options(),
            )
            .await
            .unwrap(),
        );
        let accounting = serde_json::json!({
            "accounting_version":gents_protocol::rendered_request::CONTEXT_ACCOUNTING_VERSION,
            "history_stubbing": {"stubbed_results": 0, "original_bytes": 0, "stub_bytes": 0},
            "turn_index":0, "attempt":0, "estimator":"openai_chat_wire_json_bytes_div_4_v1",
            "components":{"messages":1,"documents":0,"tool_schemas":0,"additional_parameters":0,"output_schema":0},
            "estimated_input_tokens":1, "context_window":10000,
            "compaction_threshold_basis_points":7500,"compaction_threshold_tokens":7500,
            "compaction_reason":"below_threshold"
        });
        let read = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let database = WireDatabase::spawn(
            serde_json::json!({"InferenceCall": [{
                "node_did": "node", "call_state": "completed",
                "request_doc_id": "foreign-physical", "request_id": "request",
                "call_id": "call", "call_seq": 1,
                "context_accounting_json": accounting.to_string()
            }]}),
            {
                let read = read.clone();
                std::sync::Arc::new(move |collection| {
                    read.lock().unwrap().push(collection);
                    Box::pin(async { Ok(()) })
                })
            },
        )
        .await;
        let details = load_session_context_details(
            &core,
            &ConfigAccess::Graphql(database.reader()),
            "node",
            Some("requester"),
            "session",
            "request",
            "call",
        )
        .await
        .unwrap();
        assert!(details.is_none());
        assert_eq!(*read.lock().unwrap(), ["InferenceCall", "AgentRequest"]);
        core.shutdown().await.unwrap();
    }

    fn reduction(key: &str, through: Option<i64>, created_at: &str) -> LoadedReduction {
        let boundary = serde_json::json!({
            "boundary_version": 2,
            "request_doc_id": "physical-req-1",
            "request_commit_cid": "cid",
            "canonical_through": through.map(|sequence| serde_json::json!({
                "doc_id": "message", "sequence": sequence, "commit_cid": "cid"
            })),
        });
        decode_reduction_summary_row(
            serde_json::from_value(serde_json::json!({
                "reduction_key": key,
                "source_boundary_json": boundary.to_string(),
                "summary": "# Continuation checkpoint\n\nWrite snake stories.",
                "messages_compacted": 12,
                "original_tokens": 16523,
                "compacted_tokens": 516,
                "created_at": created_at,
            }))
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_mid_request_compaction_is_marked_after_the_last_message_it_covered() {
        let page = [12_i64, 13, 14].into_iter().collect::<RapidHashSet<_>>();
        let mut items = Vec::new();
        attach_reduction_compaction_timeline_events(
            &mut items,
            &[
                reduction("covered", Some(13), "2026-10-29T21:14:59.563619Z"),
                reduction("older-page", Some(4), "2026-10-29T21:00:00Z"),
                reduction("no-boundary", None, "2026-10-29T21:01:00Z"),
            ],
            &page,
        );
        let [RenderedTimelineItem::SessionCompaction {
            item_key,
            sequence,
            messages_compacted,
            summary,
            files_read,
            ..
        }] = items.as_slice()
        else {
            panic!("expected one compaction marker, got {items:?}");
        };
        assert_eq!(item_key, "request-compaction:covered");
        assert_eq!(*sequence, 13);
        assert_eq!(*messages_compacted, Some(12));
        assert_eq!(
            summary.as_deref(),
            Some("# Continuation checkpoint\n\nWrite snake stories.")
        );
        /* a mid-request compaction records no file lists */
        assert_eq!(files_read, &None);
    }

    #[test]
    fn the_session_counts_both_kinds_of_compaction_oldest_first() {
        let entry: gents_protocol::row::CompactionEntryRow =
            serde_json::from_value(serde_json::json!({
                "compaction_key": "session-entry",
                "sequence": 1,
                "messages_compacted": 4,
                "compacted_through_sequence": 7,
                "created_at": "2026-10-29T21:20:00Z"
            }))
            .unwrap();
        let reductions = [reduction(
            "mid-request",
            Some(13),
            "2026-10-29T21:14:59.563619Z",
        )];
        let keys = |views: Vec<SessionCompactionView>| {
            views
                .into_iter()
                .map(|view| view.compaction_key)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(session_compaction_views(
                std::slice::from_ref(&entry),
                &RapidHashMap::new(),
                Some(&reductions)
            )),
            ["mid-request", "session-entry"]
        );
        /* each names the row that marks it and the message it follows, so
        the meter can open the session there */
        /* a start-of-request entry is placed at its request's first message */
        let starts = [("session-entry".to_string(), 20_i64)]
            .into_iter()
            .collect();
        let placed =
            session_compaction_views(std::slice::from_ref(&entry), &starts, Some(&reductions))
                .into_iter()
                .map(|view| (view.item_key, view.message_sequence))
                .collect::<Vec<_>>();
        assert_eq!(
            placed,
            [
                (Some("request-compaction:mid-request".to_string()), Some(13)),
                (
                    Some("session-compaction:session-entry".to_string()),
                    Some(20)
                ),
            ]
        );
        /* reductions that failed to load leave the session entries alone */
        assert_eq!(
            keys(session_compaction_views(
                std::slice::from_ref(&entry),
                &RapidHashMap::new(),
                None
            )),
            ["session-entry"]
        );
    }

    #[test]
    fn a_compacted_call_leaves_the_reduction_summary_once_its_marker_is_shown() {
        let call = |call_seq: i64, reason: &str| {
            let mut context = decode_request_context_row(&serde_json::json!({
                "request_doc_id": "physical-req-1",
                "request_id": "req-1",
                "call_id": format!("call-{call_seq}"),
                "call_seq": call_seq,
                "queued_at": format!("2026-10-29T21:14:5{call_seq}Z"),
                "context_accounting_json": serde_json::json!({
                    "accounting_version":
                        gents_protocol::rendered_request::CONTEXT_ACCOUNTING_VERSION,
                    "history_stubbing": {"stubbed_results": 0, "original_bytes": 0,
                        "stub_bytes": 0},
                    "attempt": 0, "compaction_reason": reason,
                    "compaction_threshold_basis_points": 250,
                    "compaction_threshold_tokens": 25000,
                    "components": {"additional_parameters": 35, "documents": 0,
                        "messages": 2611, "output_schema": 0, "tool_schemas": 8212},
                    "configured_max_output_tokens": 64000, "context_window": 1000000,
                    "effective_max_output_tokens": 64000, "estimated_input_tokens": 10858,
                    "estimator": "claude_messages_wire_json_bytes_div_4_v1",
                    "pre_compaction_input_tokens": 26865, "turn_index": 1
                }).to_string(),
            }))
            .unwrap()
            .unwrap();
            context.anchor_sequence = Some(12);
            context
        };
        let page = [12_i64].into_iter().collect::<RapidHashSet<_>>();
        let counts = |history, compactions_shown| {
            let mut items = Vec::new();
            attach_context_reduction_timeline_events(&mut items, history, &page, compactions_shown);
            items
                .iter()
                .filter_map(|item| match item {
                    RenderedTimelineItem::RequestContextReductionSummary {
                        compacted_count,
                        repaired_count,
                        ..
                    } => Some((*compacted_count, *repaired_count)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(counts(vec![call(3, "compacted")], true).is_empty());
        assert_eq!(
            counts(
                vec![call(2, "provider_view_repaired"), call(3, "compacted")],
                true
            ),
            [(0, 1)]
        );
        /* without the reductions there is no marker, so the summary keeps it */
        assert_eq!(counts(vec![call(3, "compacted")], false), [(1, 0)]);
    }

    fn marker(key: &str, sequence: i64, timestamp: &str) -> (i64, RenderedTimelineItem) {
        (
            sequence,
            RenderedTimelineItem::SessionCompaction {
                item_key: key.into(),
                sequence,
                messages_compacted: None,
                original_tokens: None,
                compacted_tokens: None,
                timestamp: Some(timestamp.into()),
                summary: None,
                files_read: None,
                files_modified: None,
            },
        )
    }

    fn message(key: &str, sequence: i64) -> RenderedTimelineItem {
        RenderedTimelineItem::AssistantMessage {
            request_turn: None,
            item_key: key.into(),
            request_id: None,
            sequence: Some(sequence),
            content: Some(key.into()),
            reasoning: None,
            timestamp: None,
            reconstruction: MessageReconstructionView {
                state: ReconstructionState::Ready,
                error: None,
                denied_dependency_doc_id: None,
            },
        }
    }

    fn keys(items: &[RenderedTimelineItem]) -> Vec<&str> {
        items
            .iter()
            .map(|item| match item {
                RenderedTimelineItem::SessionCompaction { item_key, .. }
                | RenderedTimelineItem::AssistantMessage { item_key, .. }
                | RenderedTimelineItem::PendingUserTurn { item_key, .. } => item_key.as_str(),
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn compactions_after_one_message_read_in_the_order_they_happened() {
        let mut items = vec![message("m13", 13), message("m14", 14)];
        attach_compaction_markers(
            &mut items,
            vec![
                marker("today", 13, "2026-10-30T17:06:48Z"),
                marker("yesterday", 13, "2026-10-29T21:14:59.563619Z"),
            ],
        );
        assert_eq!(keys(&items), ["m13", "yesterday", "today", "m14"]);
    }

    #[test]
    fn a_compaction_follows_its_message_past_a_pending_turn_drawn_ahead_of_it() {
        let pending = RenderedTimelineItem::PendingUserTurn {
            question_reply: None,
            item_key: "pending".into(),
            request_id: "request".into(),
            started_goal_id: None,
            content: "queued".into(),
            captured_context: None,
            attachments: None,
            selected_skill_ids: vec![],
            lifecycle_state: None,
            folded_into_request_id: None,
            origin: None,
            created_at: None,
        };
        let mut items = vec![pending, message("m5", 5), message("m6", 6)];
        attach_compaction_markers(
            &mut items,
            vec![marker("compaction", 5, "2026-10-30T17:00:00Z")],
        );
        assert_eq!(keys(&items), ["pending", "m5", "compaction", "m6"]);
    }

    #[test]
    fn a_start_of_request_compaction_is_placed_where_its_request_began() {
        let entry: gents_protocol::row::CompactionEntryRow =
            serde_json::from_value(serde_json::json!({
                "compaction_key": "entry",
                "compacted_through_sequence": 13
            }))
            .unwrap();
        let starts = [("entry".to_string(), 86_i64)].into_iter().collect();
        assert_eq!(session_compaction_anchor(&entry, &starts, true), Some(86));
        assert_eq!(session_compaction_anchor(&entry, &starts, false), Some(86));
        /* a fork's copy names no request: the last message it compacted */
        assert_eq!(
            session_compaction_anchor(&entry, &RapidHashMap::new(), true),
            Some(13)
        );
        assert_eq!(
            session_compaction_anchor(&entry, &RapidHashMap::new(), false),
            Some(13)
        );
        /* page markers must not fall back to compacted_through_sequence for an off-page request */
        let off_page_entry: gents_protocol::row::CompactionEntryRow =
            serde_json::from_value(serde_json::json!({
                "compaction_key": "off-page-entry",
                "request_doc_id": "req-next",
                "compacted_through_sequence": 13
            }))
            .unwrap();
        assert_eq!(
            session_compaction_anchor(&off_page_entry, &RapidHashMap::new(), false),
            None
        );
        assert_eq!(
            session_compaction_anchor(&off_page_entry, &RapidHashMap::new(), true),
            Some(13)
        );
    }

    #[tokio::test]
    async fn a_read_carries_the_summaries_of_the_markers_it_draws_only() {
        use gents_store::identity::NodeIdentity as _;
        let home = tempfile::tempdir().unwrap();
        let identity =
            gents_store::identity::KeyIdentity::load_or_create(home.path().join("node.key"), None)
                .unwrap();
        let reader = identity.did().to_owned();
        let node = std::sync::Arc::new(
            gents::defra_node::Node::builder()
                .with_node_identity_did(&reader)
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();
        let boundary = |request_doc_id: &str, sequence: i64| {
            serde_json::json!({
                "boundary_version": 2,
                "request_doc_id": request_doc_id,
                "request_commit_cid": "cid",
                "canonical_through": { "doc_id": "msg", "sequence": sequence, "commit_cid": "cid" }
            })
            .to_string()
        };
        let inputs = vec![
            (
                "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                serde_json::json!({
                    "message_key": "req-1:1", "session_id": "session", "node_did": reader,
                    "request_doc_id": "req-1", "requester_did": reader,
                    "publication": {"kind": "request_execution", "execution_generation": "gen"},
                    "outcome": "complete", "sequence": 1, "role": "assistant", "blocks": null,
                    "created_at": "2026-10-30T16:59:00Z"
                }),
            ),
            (
                "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                serde_json::json!({
                    "message_key": "req-4:4", "session_id": "session", "node_did": reader,
                    "request_doc_id": "req-4", "requester_did": reader,
                    "publication": {"kind": "request_execution", "execution_generation": "gen"},
                    "outcome": "complete", "sequence": 4, "role": "assistant", "blocks": null,
                    "created_at": "2026-10-30T17:00:00Z"
                }),
            ),
            (
                "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                serde_json::json!({
                    "message_key": "req-9:9", "session_id": "session", "node_did": reader,
                    "request_doc_id": "req-9", "requester_did": reader,
                    "publication": {"kind": "request_execution", "execution_generation": "gen"},
                    "outcome": "complete", "sequence": 9, "role": "assistant", "blocks": null,
                    "created_at": "2026-10-30T17:01:00Z"
                }),
            ),
            (
                "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }",
                serde_json::json!({
                    "compaction_key": "off-page", "node_did": reader, "session_id": "session",
                    "requester_did": reader, "request_doc_id": "req-1", "sequence": 1,
                    "compacted_through_sequence": 1, "summary": "Off-page summary",
                    "created_at": "2026-10-30T16:59:00Z"
                }),
            ),
            (
                "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }",
                serde_json::json!({
                    "compaction_key": "drawn", "node_did": reader, "session_id": "session",
                    "requester_did": reader, "request_doc_id": "req-4", "sequence": 2,
                    "compacted_through_sequence": 3, "summary": "## Goal\nKept.",
                    "files_read": "[\"src/lib.rs\"]", "created_at": "2026-10-30T17:00:00Z"
                }),
            ),
            (
                "mutation($input: ProviderContextReductionMutationInputArg!) { create_ProviderContextReduction(input: $input) { _docID } }",
                serde_json::json!({
                    "reduction_key": "off-page-red", "node_did": reader, "session_id": "session",
                    "requester_did": reader, "request_id": "req-1", "request_doc_id": "req-1",
                    "request_commit_cid": "cid", "reduction_index": 0, "turn_index": 0,
                    "source_boundary_json": boundary("req-1", 1),
                    "compacted_prefix_json": "[]", "retained_suffix_json": "[]", "pair_closed": true,
                    "checkpoint_messages_json": "[]", "replay_associations_json": "{}",
                    "summary": "Off-page reduction", "messages_compacted": 1, "original_tokens": 10,
                    "compacted_tokens": 5, "created_at": "2026-10-30T16:59:30Z"
                }),
            ),
            (
                "mutation($input: ProviderContextReductionMutationInputArg!) { create_ProviderContextReduction(input: $input) { _docID } }",
                serde_json::json!({
                    "reduction_key": "mid", "node_did": reader, "session_id": "session",
                    "requester_did": reader, "request_id": "req-9", "request_doc_id": "req-9",
                    "request_commit_cid": "cid", "reduction_index": 0, "turn_index": 0,
                    "source_boundary_json": boundary("req-9", 9),
                    "compacted_prefix_json": "[]", "retained_suffix_json": "[]", "pair_closed": true,
                    "checkpoint_messages_json": "[]", "replay_associations_json": "{}",
                    "summary": "  ", "messages_compacted": 0, "original_tokens": 0,
                    "compacted_tokens": 0, "created_at": "2026-10-30T17:01:00Z"
                }),
            ),
        ];
        ConfigAccess::transact_local_write(&node, None, "test.marker_summaries", |txn| {
            let inputs = inputs.clone();
            Box::pin(async move {
                for (mutation, input) in inputs {
                    txn.execute_with_variables(mutation, &serde_json::json!({"input": input}))
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
        let access = ConfigAccess::local_as(node, reader.parse().unwrap());
        let page_messages = [(4_u32, "req-4"), (9_u32, "req-9")]
            .into_iter()
            .map(|(sequence, req_doc)| TranscriptMessageRow {
                doc_id: format!("msg-{sequence}"),
                message: serde_json::from_value(serde_json::json!({
                    "message_key": format!("{req_doc}:{sequence}"),
                    "session_id": "session",
                    "node_did": reader,
                    "requester_did": reader,
                    "request_doc_id": req_doc,
                    "sequence": sequence,
                    "role": "assistant",
                    "outcome": "complete",
                    "blocks": [],
                    "publication": {"kind": "request_execution", "execution_generation": "gen"},
                    "created_at": "2026-10-30T17:00:00Z"
                }))
                .unwrap(),
            })
            .collect::<Vec<_>>();
        let extract = |items: &[RenderedTimelineItem]| {
            items
                .iter()
                .filter_map(|item| match item {
                    RenderedTimelineItem::SessionCompaction {
                        item_key,
                        summary,
                        files_read,
                        ..
                    } => Some((item_key.clone(), summary.clone(), files_read.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let mut page_items = vec![message("m4", 4), message("m9", 9)];
        attach_page_context_markers_on(
            &access,
            "session",
            &reader,
            Some(&reader),
            &page_messages,
            &mut page_items,
        )
        .await
        .expect("page markers");

        let mut history_items = vec![message("m4", 4), message("m9", 9)];
        let history = attach_context_history_rows_on(
            &access,
            "session",
            &reader,
            Some(&reader),
            &page_messages,
            &mut history_items,
        )
        .await
        .expect("context history");

        let expected = [
            (
                "session-compaction:drawn".to_string(),
                Some("## Goal\nKept.".to_string()),
                Some(vec!["src/lib.rs".to_string()]),
            ),
            /* a blank summary is no summary: nothing to open */
            ("request-compaction:mid".to_string(), None, None),
        ];
        assert_eq!(extract(&page_items), expected);
        assert_eq!(extract(&history_items), expected);
        assert_eq!(history.compactions.expect("compactions").len(), 4);
    }

    #[test]
    fn reduction_summary_view_omits_large_payload_blobs() {
        use gents_protocol::views::View as _;
        let scope = gents_session::views::transcript::Scope::Session(
            gents_protocol::session::SessionScope {
                node_did: "node".into(),
                session_id: "session".into(),
                requester_did: None,
            },
        );
        let rendered =
            ReductionSummaryView(gents_session::views::reductions::ReductionRows::new(scope))
                .query("reader")
                .render();
        for omitted in [
            "compacted_prefix_json",
            "retained_suffix_json",
            "checkpoint_messages_json",
            "replay_associations_json",
        ] {
            assert!(
                !rendered.document.contains(omitted),
                "ReductionSummaryView must omit {omitted}: {}",
                rendered.document
            );
        }
        for kept in [
            "reduction_key",
            "request_doc_id",
            "source_boundary_json",
            "summary",
            "messages_compacted",
            "original_tokens",
            "compacted_tokens",
            "created_at",
        ] {
            assert!(
                rendered.document.contains(kept),
                "ReductionSummaryView must select {kept}: {}",
                rendered.document
            );
        }
    }

    #[tokio::test]
    async fn page_context_markers_and_context_history_bound_queries_and_reuse_starts() {
        use gents_store::identity::NodeIdentity as _;

        let home = tempfile::tempdir().unwrap();
        let identity =
            gents_store::identity::KeyIdentity::load_or_create(home.path().join("node.key"), None)
                .unwrap();
        let reader = identity.did().to_owned();
        let node = std::sync::Arc::new(
            gents::defra_node::Node::builder()
                .with_node_identity_did(&reader)
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();

        let mut statements = Vec::new();
        for i in 0..=6_i64 {
            let start_seq = i * 2;
            let req_doc = format!("req-{i}");
            for offset in 0..=1_i64 {
                let seq = start_seq + offset;
                statements.push((
                    "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                    serde_json::json!({
                        "message_key": format!("{req_doc}:{seq}"),
                        "session_id": "session",
                        "node_did": reader,
                        "request_doc_id": req_doc,
                        "requester_did": reader,
                        "publication": {"kind": "request_execution", "execution_generation": "gen"},
                        "outcome": "complete",
                        "sequence": seq,
                        "role": "assistant",
                        "blocks": null,
                        "created_at": format!("2026-10-30T10:{i:02}:00Z")
                    }),
                ));
            }
            statements.push((
                "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }",
                serde_json::json!({
                    "compaction_key": format!("comp-{i}"),
                    "node_did": reader,
                    "session_id": "session",
                    "requester_did": reader,
                    "request_doc_id": req_doc,
                    "sequence": i + 1,
                    "compacted_through_sequence": start_seq + 1,
                    "summary": format!("Summary {i}"),
                    "messages_compacted": 2,
                    "original_tokens": 200,
                    "compacted_tokens": 50,
                    "created_at": format!("2026-10-30T11:{i:02}:00Z")
                }),
            ));
        }
        // On-page request req-7 (sequences 20, 21) + its start-of-request compaction comp-7
        // + a fork copy at sequence 21 with no request_doc_id.
        for seq in [20_i64, 21_i64] {
            statements.push((
                "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                serde_json::json!({
                    "message_key": format!("req-7:{seq}"),
                    "session_id": "session",
                    "node_did": reader,
                    "request_doc_id": "req-7",
                    "requester_did": reader,
                    "publication": {"kind": "request_execution", "execution_generation": "gen"},
                    "outcome": "complete",
                    "sequence": seq,
                    "role": "assistant",
                    "blocks": null,
                    "created_at": "2026-10-30T12:00:00Z"
                }),
            ));
        }
        statements.push((
            "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }",
            serde_json::json!({
                "compaction_key": "comp-7",
                "node_did": reader,
                "session_id": "session",
                "requester_did": reader,
                "request_doc_id": "req-7",
                "sequence": 8,
                "compacted_through_sequence": 13,
                "summary": "## On-page summary",
                "files_read": "[\"src/main.rs\"]",
                "messages_compacted": 3,
                "original_tokens": 400,
                "compacted_tokens": 100,
                "created_at": "2026-10-30T12:00:00Z"
            }),
        ));
        statements.push((
            "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }",
            serde_json::json!({
                "compaction_key": "comp-fork",
                "node_did": reader,
                "session_id": "session",
                "requester_did": reader,
                "sequence": 9,
                "compacted_through_sequence": 21,
                "summary": "## Fork summary",
                "files_modified": "[\"src/lib.rs\"]",
                "messages_compacted": 1,
                "original_tokens": 100,
                "compacted_tokens": 40,
                "created_at": "2026-10-30T12:01:00Z"
            }),
        ));
        statements.push((
            "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }",
            serde_json::json!({
                "compaction_key": "comp-fork-older",
                "node_did": reader,
                "session_id": "session",
                "requester_did": reader,
                "request_doc_id": null,
                "sequence": 10,
                "compacted_through_sequence": 13,
                "summary": "## Older fork summary",
                "messages_compacted": 1,
                "original_tokens": 100,
                "compacted_tokens": 40,
                "created_at": "2026-10-30T11:06:30Z"
            }),
        ));
        // Off-page reduction (seq 2) and on-page mid-request reduction from a request not on the page (seq 20).
        for (key, req_doc, seq, created_at) in [
            ("red-off", "req-2", 2_i64, "2026-10-30T11:02:30Z"),
            (
                "red-on-other-req",
                "req-unseen-on-page",
                20_i64,
                "2026-10-30T12:02:00Z",
            ),
        ] {
            let boundary = serde_json::json!({
                "boundary_version": 2,
                "request_doc_id": req_doc,
                "request_commit_cid": "cid",
                "canonical_through": { "doc_id": "msg", "sequence": seq, "commit_cid": "cid" }
            });
            statements.push((
                "mutation($input: ProviderContextReductionMutationInputArg!) { create_ProviderContextReduction(input: $input) { _docID } }",
                serde_json::json!({
                    "reduction_key": key,
                    "node_did": reader,
                    "session_id": "session",
                    "requester_did": reader,
                    "request_id": req_doc,
                    "request_doc_id": req_doc,
                    "request_commit_cid": "cid",
                    "reduction_index": 1,
                    "turn_index": 1,
                    "source_boundary_json": boundary.to_string(),
                    "compacted_prefix_json": "[\"large-prefix\"]",
                    "retained_suffix_json": "[\"large-suffix\"]",
                    "pair_closed": true,
                    "checkpoint_messages_json": "[\"large-checkpoint\"]",
                    "replay_associations_json": "{\"large\":true}",
                    "summary": format!("Reduction {key}"),
                    "messages_compacted": 5,
                    "original_tokens": 1000,
                    "compacted_tokens": 200,
                    "created_at": created_at
                }),
            ));
        }

        ConfigAccess::transact_local_write(&node, None, "test.context_markers_seed", |txn| {
            let statements = statements.clone();
            Box::pin(async move {
                for (mutation, input) in statements {
                    txn.execute_with_variables(mutation, &serde_json::json!({"input": input}))
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

        let access = ConfigAccess::local_as(node, reader.parse().unwrap());
        let page_messages = [20_u32, 21_u32]
            .into_iter()
            .map(|sequence| TranscriptMessageRow {
                doc_id: format!("msg-{sequence}"),
                message: serde_json::from_value(serde_json::json!({
                    "message_key": format!("req-7:{sequence}"),
                    "session_id": "session",
                    "node_did": reader,
                    "requester_did": reader,
                    "request_doc_id": "req-7",
                    "sequence": sequence,
                    "role": "assistant",
                    "outcome": "complete",
                    "blocks": [],
                    "publication": {"kind": "request_execution", "execution_generation": "gen"},
                    "created_at": "2026-10-30T12:00:00Z"
                }))
                .unwrap(),
            })
            .collect::<Vec<_>>();

        // 1. Empty page -> 0 RTTs.
        let empty_reads = crate::test_support::CountingRead::new(access.clone());
        let mut empty_items = Vec::new();
        attach_page_context_markers_on(
            &empty_reads,
            "session",
            &reader,
            Some(&reader),
            &[],
            &mut empty_items,
        )
        .await
        .unwrap();
        assert_eq!(empty_reads.queries(), 0);
        assert!(empty_items.is_empty());

        // 2. Page-only markers: 2 queries total (0 load_compaction_request_starts, 0 fill_marker_summaries),
        //    preserves on-page CompactionEntry + fork copy + mid-request reduction even if its request_doc_id is not in page_messages.
        let page_reads = crate::test_support::CountingRead::new(access.clone());
        let mut page_items = vec![message("m20", 20), message("m21", 21)];
        attach_page_context_markers_on(
            &page_reads,
            "session",
            &reader,
            Some(&reader),
            &page_messages,
            &mut page_items,
        )
        .await
        .unwrap();
        assert_eq!(page_reads.queries(), 2);
        assert_eq!(
            keys(&page_items),
            [
                "m20",
                "session-compaction:comp-7",
                "request-compaction:red-on-other-req",
                "m21",
                "session-compaction:comp-fork",
            ]
        );
        assert!(page_items.iter().any(|item| matches!(
            item,
            RenderedTimelineItem::SessionCompaction {
                item_key,
                summary: Some(summary),
                files_read: Some(files_read),
                ..
            } if item_key == "session-compaction:comp-7"
                && summary == "## On-page summary"
                && files_read == &vec!["src/main.rs".to_owned()]
        )));

        // 3. Full session context history: 3 queries total (compactions+reductions, request_context_history,
        //    and newest-5 off-page load_compaction_request_starts), no fill_marker_summaries double fetch.
        let full_reads = crate::test_support::CountingRead::new(access.clone());
        let mut full_items = vec![message("m20", 20), message("m21", 21)];
        let history = attach_context_history_rows_on(
            &full_reads,
            "session",
            &reader,
            Some(&reader),
            &page_messages,
            &mut full_items,
        )
        .await
        .unwrap();
        assert_eq!(full_reads.queries(), 3);
        assert_eq!(keys(&full_items), keys(&page_items));
        let compactions = history.compactions.expect("compactions loaded");
        assert_eq!(compactions.len(), 12);
        let seq_by_key = compactions
            .iter()
            .map(|view| (view.compaction_key.as_str(), view.message_sequence))
            .collect::<RapidHashMap<_, _>>();
        // On-page entry reused anchor from request_starts.
        assert_eq!(seq_by_key.get("comp-7"), Some(&Some(20)));
        // Newest 5 off-page entries (comp-2..=comp-6) resolved their request start (even sequence).
        for i in 2..=6_i64 {
            assert_eq!(
                seq_by_key.get(format!("comp-{i}").as_str()),
                Some(&Some(i * 2)),
                "newest 5 off-page entry comp-{i} must resolve start sequence"
            );
        }
        // Older off-page entries beyond newest 5 (comp-0, comp-1) fall back to compacted_through_sequence (odd sequence).
        for i in 0..=1_i64 {
            assert_eq!(
                seq_by_key.get(format!("comp-{i}").as_str()),
                Some(&Some(i * 2 + 1)),
                "older off-page entry comp-{i} must not trigger extra start query"
            );
        }

        // 4. Older page [12, 13] (req-6): comp-7 has compacted_through_sequence = 13 but belongs
        //    to off-page req-7, so it must NOT leak onto [12, 13], while comp-fork-older (request_doc_id = null)
        //    at sequence 13 MUST still appear.
        let older_page_messages = [12_u32, 13_u32]
            .into_iter()
            .map(|sequence| TranscriptMessageRow {
                doc_id: format!("msg-{sequence}"),
                message: serde_json::from_value(serde_json::json!({
                    "message_key": format!("req-6:{sequence}"),
                    "session_id": "session",
                    "node_did": reader,
                    "requester_did": reader,
                    "request_doc_id": "req-6",
                    "sequence": sequence,
                    "role": "assistant",
                    "outcome": "complete",
                    "blocks": [],
                    "publication": {"kind": "request_execution", "execution_generation": "gen"},
                    "created_at": "2026-10-30T10:06:00Z"
                }))
                .unwrap(),
            })
            .collect::<Vec<_>>();
        let mut older_page_items = vec![message("m12", 12), message("m13", 13)];
        attach_page_context_markers_on(
            &access,
            "session",
            &reader,
            Some(&reader),
            &older_page_messages,
            &mut older_page_items,
        )
        .await
        .unwrap();
        let mut older_full_items = vec![message("m12", 12), message("m13", 13)];
        attach_context_history_rows_on(
            &access,
            "session",
            &reader,
            Some(&reader),
            &older_page_messages,
            &mut older_full_items,
        )
        .await
        .unwrap();
        assert_eq!(
            keys(&older_page_items),
            [
                "m12",
                "session-compaction:comp-6",
                "m13",
                "session-compaction:comp-fork-older",
            ]
        );
        assert_eq!(keys(&older_full_items), keys(&older_page_items));
    }

    #[tokio::test]
    async fn session_rows_older_page_omits_newer_start_of_request_compaction_and_matches_snapshot()
    {
        let desktop = crate::tests::support::served_desktop().await;
        let node_did = desktop.node_did().to_owned();
        let requester = desktop.core.node_identity().did().to_owned();
        let access = desktop.runtime.user_graphql_access();

        let session_resp = access
            .write(
                "test.session_rows_pagination.session",
                &format!(
                    r#"mutation {{ create_AgentSession(input: {{ node_did: "{}", session_id: "sess-page", requester_did: "{}", agent_did: "{}", created_at: "2026-10-30T10:00:00Z" }}) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(&node_did),
                    gents_store::graphql::escape_graphql_string(&requester),
                    gents_store::graphql::escape_graphql_string(&desktop.agent.agent_did),
                ),
            )
            .await
            .unwrap();
        let _session_doc =
            gents_store::graphql::created_doc_id(&session_resp, "AgentSession").unwrap();

        let mut req_docs = Vec::new();
        for (req_id, created_at) in [
            ("req-1", "2026-10-30T10:00:00Z"),
            ("req-2", "2026-10-30T10:01:00Z"),
        ] {
            let resp = access
                .write(
                    "test.session_rows_pagination.request",
                    &format!(
                        r#"mutation {{ create_AgentRequest(input: {{ request_id: "{req_id}", purpose: "normal", node_did: "{}", requester_did: "{}", agent_did: "{}", session_id: "sess-page", content: "{req_id}", lifecycle_state: "completed", created_at: "{created_at}" }}) {{ _docID }} }}"#,
                        gents_store::graphql::escape_graphql_string(&node_did),
                        gents_store::graphql::escape_graphql_string(&requester),
                        gents_store::graphql::escape_graphql_string(&desktop.agent.agent_did),
                    ),
                )
                .await
                .unwrap();
            req_docs.push(gents_store::graphql::created_doc_id(&resp, "AgentRequest").unwrap());
        }
        let (req1_doc, req2_doc) = (&req_docs[0], &req_docs[1]);

        let mut statements = Vec::new();
        for (req_doc, seqs, created_at) in [
            (req1_doc.as_str(), [1_i64, 2_i64], "2026-10-30T10:00:00Z"),
            (req2_doc.as_str(), [3_i64, 4_i64], "2026-10-30T10:01:00Z"),
        ] {
            for seq in seqs {
                statements.push((
                    "AgentMessage",
                    serde_json::json!({
                        "message_key": format!("{req_doc}:{seq}"),
                        "session_id": "sess-page",
                        "node_did": node_did,
                        "request_doc_id": req_doc,
                        "requester_did": requester,
                        "publication": {"kind": "request_execution", "execution_generation": "gen"},
                        "outcome": "complete",
                        "sequence": seq,
                        "role": "assistant",
                        "blocks": null,
                        "created_at": created_at
                    }),
                ));
            }
        }
        statements.push((
            "CompactionEntry",
            serde_json::json!({
                "compaction_key": "comp-2",
                "node_did": node_did,
                "session_id": "sess-page",
                "requester_did": requester,
                "request_doc_id": req2_doc,
                "sequence": 1,
                "compacted_through_sequence": 2,
                "summary": "## Compaction 2",
                "messages_compacted": 2,
                "original_tokens": 200,
                "compacted_tokens": 50,
                "created_at": "2026-10-30T10:01:00Z"
            }),
        ));
        statements.push((
            "CompactionEntry",
            serde_json::json!({
                "compaction_key": "comp-fork",
                "node_did": node_did,
                "session_id": "sess-page",
                "requester_did": requester,
                "request_doc_id": null,
                "sequence": 2,
                "compacted_through_sequence": 2,
                "summary": "## Fork compaction",
                "messages_compacted": 2,
                "original_tokens": 200,
                "compacted_tokens": 50,
                "created_at": "2026-10-30T10:00:30Z"
            }),
        ));
        statements.push((
            "ProviderContextReduction",
            serde_json::json!({
                "reduction_key": "mid-request",
                "node_did": node_did,
                "session_id": "sess-page",
                "requester_did": requester,
                "request_doc_id": req2_doc,
                "source_boundary_json": serde_json::json!({
                    "boundary_version": 2,
                    "request_doc_id": req2_doc,
                    "request_commit_cid": "cid",
                    "canonical_through": {"doc_id": "message-3", "sequence": 3, "commit_cid": "cid"}
                }).to_string(),
                "summary": "## Mid-request reduction",
                "checkpoint_messages_json": "private replay payload",
                "messages_compacted": 1,
                "original_tokens": 200,
                "compacted_tokens": 50,
                "created_at": "2026-10-30T10:01:30Z",
            }),
        ));
        for (collection, input) in statements {
            let literal = gents_protocol::graphql::graphql_input_literal(&input).unwrap();
            access
                .write(
                    "test.session_rows_pagination.seed",
                    &format!("mutation {{ create_{collection}(input: {literal}) {{ _docID }} }}"),
                )
                .await
                .unwrap();
        }

        // Wait for the client observer store to see `sess-page`.
        let mut updates = desktop.core.store_updates();
        tokio::time::timeout(gents_store::test_support::STALL_CEILING, async {
            while !desktop
                .core
                .stores()
                .snapshot(&node_did)
                .sessions
                .iter()
                .any(|session| session.session_id == "sess-page")
            {
                updates.changed().await.unwrap();
            }
        })
        .await
        .expect("observer sees sess-page");

        let marker_keys_with_seq = |items: &[RenderedTimelineItem]| {
            items
                .iter()
                .filter_map(|item| match item {
                    RenderedTimelineItem::SessionCompaction {
                        item_key, sequence, ..
                    } => Some((item_key.clone(), *sequence)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let tip = crate::commands::session_rows(
            &desktop.core,
            "sess-page".to_owned(),
            Some(node_did.clone()),
            crate::types::SessionRowsWindow::Tip,
            Some(2),
        )
        .await
        .unwrap();
        assert_eq!(
            marker_keys_with_seq(&tip.rows),
            [
                ("session-compaction:comp-2".to_owned(), 3),
                ("request-compaction:mid-request".to_owned(), 3),
            ]
        );

        let older = crate::commands::session_rows(
            &desktop.core,
            "sess-page".to_owned(),
            Some(node_did.clone()),
            crate::types::SessionRowsWindow::Before { sequence: 3 },
            Some(2),
        )
        .await
        .unwrap();
        assert_eq!(
            marker_keys_with_seq(&older.rows),
            [("session-compaction:comp-fork".to_owned(), 2)]
        );

        let older_transcript =
            gents_observe::client_projection::query::load_session_transcript_window_on(
                &access,
                "sess-page",
                Some(&node_did),
                Some(&requester),
                gents_observe::client_projection::query::TranscriptWindow::Before(3),
                Some(2),
            )
            .await
            .unwrap();
        let snapshot = crate::snapshot::build_session_snapshot_for_node_with_transcript(
            desktop.core.as_ref(),
            &access,
            Some(&node_did),
            "sess-page",
            None,
            crate::snapshot::SessionReadInputs {
                transcript_store: Some(&older_transcript.store),
                canonical_dependencies: Some(&older_transcript.canonical_dependencies),
                context_store: None,
                prompt_ownership: None,
                context_totals_exact: false,
                include_live_tail: false,
                request_projection: None,
            },
        )
        .await
        .unwrap()
        .expect("session snapshot");
        assert_eq!(
            marker_keys_with_seq(&snapshot.timeline_items),
            marker_keys_with_seq(&older.rows)
        );

        assert_eq!(snapshot.context.session_compaction_count, Some(3));
        assert!(snapshot.context.compactions.iter().any(|entry| {
            entry.compaction_key == "mid-request" && entry.message_sequence == Some(3)
        }));

        desktop.shutdown().await;
    }
}

#[cfg(test)]
#[path = "request_context/placement_tests.rs"]
mod placement_tests;
