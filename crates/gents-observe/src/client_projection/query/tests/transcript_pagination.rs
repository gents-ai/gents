use super::super::*;
use gents_store::schema::ensure_runtime_schemas;
use std::sync::Arc;

fn fixture_view_access(node: &Arc<EmbeddedNode>) -> gents_store::config_client::ConfigAccess {
    gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        node.node_identity_did().unwrap().parse().unwrap(),
    )
}

fn canonical_header(
    alias: &str,
    key: &str,
    session: &str,
    node_did: &str,
    requester: Option<&str>,
    sequence: u32,
) -> String {
    let requester = requester
        .map(|did| format!("\"{did}\""))
        .unwrap_or_else(|| "null".into());
    format!(
        r#"{alias}: create_AgentMessage(input: {{
            message_key: "{key}", session_id: "{session}", node_did: "{node_did}",
            requester_did: {requester}, request_doc_id: "request-{session}",
            publication: {{kind: "request_execution", execution_generation: "test-generation"}},
            outcome: "complete", sequence: {sequence}, role: "assistant", blocks: [],
            created_at: "2026-08-25T00:00:00Z"
        }}) {{ _docID }}"#
    )
}

#[nuclei::test]
async fn transcript_pages_bound_canonical_headers_and_keep_stable_cursors() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let headers = (1..=100)
        .map(|sequence| {
            canonical_header(
                &format!("m{sequence}"),
                &format!("paged:{sequence}"),
                "paged",
                "did:test:node",
                None,
                sequence,
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {headers} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let tip = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "paged",
        Some("did:test:node"),
        None,
        None,
        Some(10),
    )
    .await
    .expect("tip page");
    assert_eq!(tip.query_count, 2);
    assert_eq!(tip.message_query_limit, 11);
    assert_eq!(tip.queried_rows, 12);
    let sequences = tip
        .store
        .transcript_messages
        .iter()
        .map(|row| row.message.sequence)
        .collect::<Vec<_>>();
    assert_eq!(sequences.iter().copied().min(), Some(91));
    assert_eq!(sequences.iter().copied().max(), Some(100));

    let older = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "paged",
        Some("did:test:node"),
        None,
        Some("paged:91"),
        Some(10),
    )
    .await
    .expect("older page");
    assert_eq!(older.query_count, 2);
    assert!(older.has_newer);
    assert!(older
        .store
        .transcript_messages
        .iter()
        .all(|row| row.message.sequence < 91));
}

#[nuclei::test]
async fn transcript_windows_read_either_way_from_a_message_number() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let headers = (1..=100)
        .map(|sequence| {
            canonical_header(
                &format!("m{sequence}"),
                &format!("windowed:{sequence}"),
                "windowed",
                "did:test:node",
                None,
                sequence,
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {headers} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let read = |window| {
        let node = node.clone();
        async move {
            let page = load_session_transcript_window_on(
                &fixture_view_access(&node),
                "windowed",
                Some("did:test:node"),
                None,
                window,
                Some(10),
            )
            .await
            .expect("window");
            let mut sequences = page
                .store
                .transcript_messages
                .iter()
                .map(|row| row.message.sequence)
                .collect::<Vec<_>>();
            sequences.sort_unstable();
            (
                sequences,
                page.covered,
                page.source_exhausted,
                page.query_count,
            )
        }
    };

    let (tip, covered, exhausted, queries) = read(TranscriptWindow::Tip).await;
    assert_eq!(tip, (91..=100).collect::<Vec<_>>());
    assert_eq!(
        covered,
        TranscriptSpan {
            from: Some(91),
            through: None
        }
    );
    assert!(!exhausted);
    assert_eq!(queries, 3, "boundary, paired page and request");

    let (older, covered, _, _) = read(TranscriptWindow::Before(91)).await;
    assert_eq!(older, (81..=90).collect::<Vec<_>>());
    assert_eq!(
        covered,
        TranscriptSpan {
            from: Some(81),
            through: Some(90)
        }
    );

    let (newer, covered, _, _) = read(TranscriptWindow::After(50)).await;
    assert_eq!(newer, (51..=60).collect::<Vec<_>>());
    assert_eq!(
        covered,
        TranscriptSpan {
            from: Some(51),
            through: Some(60)
        }
    );

    /* at either end the read proves the rest of the order */
    let (last, covered, exhausted, _) = read(TranscriptWindow::After(95)).await;
    assert_eq!(last, (96..=100).collect::<Vec<_>>());
    assert_eq!(
        covered,
        TranscriptSpan {
            from: Some(96),
            through: None
        }
    );
    assert!(exhausted);
    let (first, covered, exhausted, _) = read(TranscriptWindow::Before(5)).await;
    assert_eq!(first, (1..=4).collect::<Vec<_>>());
    assert_eq!(
        covered,
        TranscriptSpan {
            from: Some(0),
            through: Some(4)
        }
    );
    assert!(exhausted);
}

#[nuclei::test]
async fn transcript_pages_preserve_acp_scope_and_sequence_cursors() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let headers = [
        canonical_header(
            "kept",
            "scope:kept",
            "shared",
            "did:test:selected",
            Some("did:test:local"),
            3,
        ),
        canonical_header(
            "kept_old",
            "scope:kept-old",
            "shared",
            "did:test:selected",
            Some("did:test:local"),
            2,
        ),
        canonical_header(
            "unscoped",
            "scope:unscoped",
            "shared",
            "did:test:selected",
            None,
            1,
        ),
        canonical_header(
            "wrong_node",
            "scope:wrong-node",
            "shared",
            "did:test:other",
            Some("did:test:local"),
            4,
        ),
        canonical_header(
            "wrong_requester",
            "scope:wrong-requester",
            "shared",
            "did:test:selected",
            Some("did:test:other"),
            5,
        ),
    ]
    .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {headers} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "shared",
        Some("did:test:selected"),
        Some("did:test:local"),
        None,
        Some(10),
    )
    .await
    .expect("scoped page");
    assert_eq!(page.store.transcript_messages.len(), 2);
    assert!(page.store.transcript_messages.iter().all(|row| {
        row.message.node_did == "did:test:selected"
            && row.message.requester_did.as_deref() == Some("did:test:local")
    }));

    let equal = [
        canonical_header("equal_a", "equal:a", "equal", "did:test:node", None, 3),
        canonical_header("equal_b", "equal:b", "equal", "did:test:node", None, 2),
        canonical_header("equal_old", "equal:old", "equal", "did:test:node", None, 1),
    ]
    .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {equal} }}")).await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "equal",
        Some("did:test:node"),
        None,
        None,
        Some(2),
    )
    .await
    .expect("newest sequence page");
    assert_eq!(page.store.transcript_messages.len(), 2);
    let mut sequences = page
        .store
        .transcript_messages
        .iter()
        .map(|row| row.message.sequence)
        .collect::<Vec<_>>();
    sequences.sort_unstable();
    assert_eq!(sequences, vec![2, 3]);

    let older = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "equal",
        Some("did:test:node"),
        None,
        Some("equal:b"),
        Some(2),
    )
    .await
    .expect("older sequence page");
    assert_eq!(older.store.transcript_messages.len(), 1);
    assert_eq!(older.store.transcript_messages[0].message.sequence, 1);

    // More ordered calls than fit the compact read. A descending fallback
    // can otherwise stop before the null row seen in the same snapshot.
    let ordered = (0..32)
        .map(|i| {
            format!(
                r#"t{i}: create_AgentToolCall(input:{{
        node_did:"did:test:node", session_id:"equal", message_sequence:1,
        tool_call_key:"ordered-{i}", tool_name:"tool", tool_call_id:"ordered-{i}"}}) {{ _docID }}"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {ordered} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let legacy = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                r#"mutation {
        create_AgentToolCall(input:{node_did:"did:test:node", session_id:"equal",
            tool_call_key:"unsequenced", tool_name:"legacy", tool_call_id:"old"}) { _docID }
    }"#,
            )
            .await,
        )
        .await;
    assert!(!legacy.has_errors(), "{:?}", legacy.errors);
    let page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "equal",
        Some("did:test:node"),
        None,
        None,
        Some(2),
    )
    .await;
    let error = page.expect_err("a narrowed tip cannot hide a legacy tool row");
    assert!(error
        .to_string()
        .contains("legacy tool calls without a message sequence"));
}

#[nuclei::test]
async fn storage_rejects_same_session_sequence_twins() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let twins = [
        canonical_header("first", "twins:first", "twins", "did:test:node", None, 2),
        canonical_header("second", "twins:second", "twins", "did:test:node", None, 2),
    ]
    .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {twins} }}")).await,
        )
        .await;
    assert!(
        response.has_errors(),
        "same-session sequence twins must be rejected"
    );
    assert!(
        response
            .errors
            .iter()
            .any(|error| error.message.contains("violates unique index")),
        "unexpected storage rejection: {:?}",
        response.errors
    );
}

#[nuclei::test]
async fn transcript_pages_bound_tool_groups_without_reintroducing_response_rows() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let tool = |id: i64, sequence: i64| {
        format!(
            r#"t{id}: create_AgentToolCall(input: {{
                tool_call_key: "tool-heavy:{id}", node_did: "did:test:node", session_id: "tool-heavy",
                message_sequence: {sequence}, tool_name: "bounded_tool",
                tool_call_id: "call-{id}", status: "completed",
                lifecycle_state: "completed"
            }}) {{ _docID }}"#
        )
    };
    let tools = (1..=321)
        .map(|sequence| tool(sequence, sequence))
        .collect::<Vec<_>>()
        .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {tools} }}")).await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "tool-heavy",
        Some("did:test:node"),
        None,
        None,
        Some(40),
    )
    .await
    .expect("bounded tool page");
    assert_eq!(page.store.tool_calls.len(), 320);
    assert_eq!(page.queried_rows, 321);
    assert!(!page.source_exhausted);

    let access = fixture_view_access(&node);
    let read = |window| {
        load_session_transcript_window_on(
            &access,
            "tool-heavy",
            Some("did:test:node"),
            None,
            window,
            Some(8),
        )
    };
    let dense = read(TranscriptWindow::Tip).await.unwrap();
    assert_eq!(dense.store.tool_calls.len(), page.store.tool_calls.len());
    assert_eq!(dense.covered, page.covered);
    assert!(!dense.source_exhausted);

    let headers = (1..=321)
        .map(|i| {
            canonical_header(
                &format!("m{i}"),
                &format!("tool-heavy:{i}"),
                "tool-heavy",
                "did:test:node",
                None,
                i,
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {headers} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    for (window, first, last) in [
        (TranscriptWindow::Tip, 314, 321),
        (TranscriptWindow::Before(200), 192, 199),
        (TranscriptWindow::After(200), 201, 208),
    ] {
        let small = read(window).await.unwrap();
        if matches!(window, TranscriptWindow::Tip) {
            assert_eq!(
                small.queried_rows, 18,
                "one boundary, nine headers and eight tools"
            );
        } else {
            assert!(small.queried_rows < 100);
        }
        assert_eq!(small.store.transcript_messages.len(), 8);
        let mut sequences = small
            .store
            .tool_calls
            .iter()
            .map(|row| row.message_sequence.unwrap())
            .collect::<Vec<_>>();
        sequences.sort_unstable();
        assert_eq!(sequences, (first..=last).collect::<Vec<_>>());
        assert!(!small.source_exhausted);
    }

    let tip = load_session_transcript_page_on(
        &access,
        "tool-heavy",
        Some("did:test:node"),
        None,
        None,
        Some(16),
    )
    .await
    .unwrap();
    assert_eq!(tip.store.tool_calls.len(), 16);
    assert_eq!(
        tip.queried_rows, 34,
        "one boundary, seventeen headers and sixteen tools"
    );
    assert_eq!(tip.query_count, 2);

    let tip_group = (402..=481)
        .map(|id| tool(id, 321))
        .collect::<Vec<_>>()
        .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {tip_group} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let full = read(TranscriptWindow::Tip).await.unwrap();
    assert_eq!(
        full.query_count, 3,
        "probe, one range-bounded pair and request attribution"
    );
    assert_eq!(
        full.queried_rows, 98,
        "one probe, nine headers and 88 tools"
    );
    assert_eq!(full.store.tool_calls.len(), 88);
    assert_eq!(full.covered.from, Some(314));
    assert_eq!(
        full.store
            .tool_calls
            .iter()
            .filter(|row| row.message_sequence == Some(321))
            .count(),
        81
    );

    let same_sequence = (322..=401)
        .map(|id| tool(id, 200))
        .collect::<Vec<_>>()
        .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                &format!("mutation {{ {same_sequence} }}"),
            )
            .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    for (window, first, last) in [
        (TranscriptWindow::Before(208), 200, 207),
        (TranscriptWindow::After(192), 193, 200),
    ] {
        let group = read(window).await.unwrap();
        assert_eq!(group.covered.from, Some(first));
        assert_eq!(group.covered.through, Some(last));
        let mut headers = group
            .store
            .transcript_messages
            .iter()
            .map(|row| i64::from(row.message.sequence))
            .collect::<Vec<_>>();
        headers.sort_unstable();
        assert_eq!(headers, (first..=last).collect::<Vec<_>>());
        let mut keys = group
            .store
            .tool_calls
            .iter()
            .map(|row| row.tool_call_key.clone())
            .collect::<Vec<_>>();
        keys.sort_unstable();
        let expected = (first..=last)
            .chain(322..=401)
            .map(|id| format!("tool-heavy:{id}"))
            .collect::<Vec<_>>();
        assert_eq!(keys, expected);
        let (next, low, high) = match window {
            TranscriptWindow::Before(_) => (
                TranscriptWindow::Before(group.covered.from.unwrap()),
                192,
                199,
            ),
            _ => (
                TranscriptWindow::After(group.covered.through.unwrap()),
                201,
                208,
            ),
        };
        let adjacent = read(next).await.unwrap();
        assert_eq!(adjacent.covered.from, Some(low));
        assert_eq!(adjacent.covered.through, Some(high));
        assert_eq!(adjacent.store.tool_calls.len(), 8);
    }
}

#[nuclei::test]
async fn operator_reads_a_local_child_session_under_its_own_scope() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let node_did = "did:test:node";
    let desktop = "did:test:desktop";
    let headers = [
        canonical_header("child_a", "child:a", "child", node_did, Some(node_did), 1),
        canonical_header("child_b", "child:b", "child", node_did, Some(node_did), 2),
        canonical_header(
            "other",
            "other:a",
            "other",
            node_did,
            Some("did:test:other"),
            1,
        ),
    ]
    .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {headers} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let desktop_page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "child",
        Some(node_did),
        Some(desktop),
        None,
        None,
    )
    .await
    .expect("desktop-scoped page");
    assert!(
        desktop_page.store.transcript_messages.is_empty(),
        "the desktop scope cannot see a LocalChild transcript"
    );

    let page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "child",
        Some(node_did),
        Some(node_did),
        None,
        None,
    )
    .await
    .expect("child page");
    assert_eq!(page.store.transcript_messages.len(), 2);
}

#[nuclei::test]
async fn transcript_payload_page_batches_exact_dependencies_without_reading_other_history() {
    use crate::client_projection::canonical_output::{
        project_canonical_message, CanonicalMessageProjection,
    };
    use gents_store::config_client::ConfigAccess;

    let node = std::sync::Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(&node).await.expect("schemas");
    for sequence in 1..=40 {
        let response = ConfigAccess::write_local(&node, "test.payload_page", &gents_store::test_support::filed_rows(&node, &format!(r#"mutation {{
            segment: create_AgentOutputSegment(input: {{
                node_did: "node", requester_did: "reader", session_id: "paged-payload",
                request_doc_id: "request-{sequence}", source: {{kind: "authored", key: "answer"}}, source_key: "authored:answer",
                writer: {{kind: "request_execution", execution_generation: "generation"}},
                ordinal: 0, runs: [{{stream: 0, bytes: 1, declaration: {{block_index: 0, part_index: 0, payload: {{kind: "text"}}}}}}],
                payload: "x", close: {{kind: "closed", outcome: "complete", segments: 1, stream_bytes: [1]}},
                created_at: "2026-10-03T00:00:00Z"
            }}) {{ _docID }}
        }}"#)).await).await.expect("segment");
        let close = response["data"]["segment"][0]["_docID"]
            .as_str()
            .expect("segment id");
        let close = escape_graphql_string(close);
        ConfigAccess::write_local(&node, "test.payload_page", &gents_store::test_support::filed_rows(&node, &format!(r#"mutation {{
            create_AgentMessage(input: {{
                message_key: "answer-{sequence}", session_id: "paged-payload", node_did: "node", requester_did: "reader",
                request_doc_id: "request-{sequence}", publication: {{kind: "request_execution", execution_generation: "generation"}},
                outcome: "complete", sequence: {sequence}, role: "assistant",
                blocks: [{{type: "text", text: {{output: {{close_doc_id: "{close}", stream: 0}}, presentation: {{kind: "full"}}}}}}],
                created_at: "2026-10-03T00:00:00Z"
            }}) {{ _docID }}
        }}"#)).await).await.expect("header");
    }
    ConfigAccess::write_local(&node, "test.unrelated_history", &gents_store::test_support::filed_rows(&node, r#"mutation {
        create_AgentOutputSegment(input: {node_did:"node", requester_did:"reader", session_id:"paged-payload",
            request_doc_id:"request-40", source:{kind:"authored", key:"unreferenced"}, source_key:"authored:unreferenced", payload:"must not read"}) { _docID }
    }"#).await).await.expect("unrelated history");
    let page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "paged-payload",
        Some("node"),
        Some("reader"),
        None,
        Some(40),
    )
    .await
    .expect("page");
    assert_eq!(page.store.transcript_messages.len(), 40);
    assert_eq!(page.canonical_dependencies.output_segments.len(), 40);
    assert_eq!(
        page.queried_rows, 80,
        "each page header and immutable single-segment closure travels once"
    );
    assert_eq!(
        page.query_count, 8,
        "one page, two closure batches, five source batches"
    );
    for header in &page.store.transcript_messages {
        assert!(matches!(
            project_canonical_message(
                header,
                &page.canonical_dependencies.output_segments,
                &[],
                &[]
            ),
            CanonicalMessageProjection::Ready(_)
        ));
    }
    let other = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "paged-payload",
        Some("node"),
        Some("other-reader"),
        None,
        Some(40),
    )
    .await
    .expect("other scope");
    assert!(other.store.transcript_messages.is_empty());
    assert!(other.canonical_dependencies.output_segments.is_empty());

    // Segments of the same request and source in another session are neither
    // read nor counted.
    ConfigAccess::write_local(
        &node,
        "test.other_session_segments",
        &gents_store::test_support::filed_rows(
            &node,
            r#"mutation {
        overlapping: create_AgentOutputSegment(input: {
            node_did:"node", requester_did:"reader", session_id:"elsewhere",
            request_doc_id:"request-40", source:{kind:"authored", key:"answer"}, source_key:"authored:answer",
            writer:{kind:"request_execution", execution_generation:"generation"}, ordinal:0,
            runs:[{stream:0, bytes:1, declaration:{block_index:0, part_index:0,
                payload:{kind:"text"}}}], payload:"y", created_at:"2026-10-03T00:00:01Z"
        }) { _docID }
        closing: create_AgentOutputSegment(input: {
            node_did:"node", requester_did:"reader", session_id:"elsewhere",
            request_doc_id:"request-40", source:{kind:"authored", key:"answer"}, source_key:"authored:answer",
            writer:{kind:"request_execution", execution_generation:"generation"},
            payload:"", close:{kind:"closed", outcome:"complete", segments:1, stream_bytes:[1]},
            created_at:"2026-10-03T00:00:01Z"
        }) { _docID }
    }"#,
        )
        .await,
    )
    .await
    .unwrap();
    let intact = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "paged-payload",
        Some("node"),
        Some("reader"),
        None,
        Some(1),
    )
    .await
    .unwrap();
    assert_eq!(intact.canonical_dependencies.output_segments.len(), 1);
    assert!(matches!(
        project_canonical_message(
            &intact.store.transcript_messages[0],
            &intact.canonical_dependencies.output_segments,
            &[],
            &[],
        ),
        CanonicalMessageProjection::Ready(_)
    ));

    // A fork's message names a closure of its source session, and is read with
    // that session's segments.
    let close = escape_graphql_string(&intact.canonical_dependencies.output_segments[0].doc_id);
    ConfigAccess::write_local(&node, "test.forked_message", &gents_store::test_support::filed_rows(&node, &format!(r#"mutation {{
        create_AgentMessage(input: {{
            message_key: "answer-40", session_id: "forked", node_did: "node", requester_did: "reader",
            request_doc_id: "request-40", publication: {{kind: "request_execution", execution_generation: "generation"}},
            outcome: "complete", sequence: 1, role: "assistant",
            blocks: [{{type: "text", text: {{output: {{close_doc_id: "{close}", stream: 0}}, presentation: {{kind: "full"}}}}}}],
            created_at: "2026-10-03T00:00:00Z"
        }}) {{ _docID }}
    }}"#)).await).await.unwrap();
    let forked = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "forked",
        Some("node"),
        Some("reader"),
        None,
        Some(1),
    )
    .await
    .unwrap();
    assert_eq!(forked.canonical_dependencies.output_segments.len(), 1);
    assert!(matches!(
        project_canonical_message(
            &forked.store.transcript_messages[0],
            &forked.canonical_dependencies.output_segments,
            &[],
            &[],
        ),
        CanonicalMessageProjection::Ready(_)
    ));

    // Look for other documents even when the named closure already has all
    // the bytes. A second physical close must still invalidate the answer.
    ConfigAccess::write_local(
        &node,
        "test.closure_twin",
        &gents_store::test_support::filed_rows(
            &node,
            r#"mutation {
        create_AgentOutputSegment(input: {
            node_did:"node", requester_did:"reader", session_id:"paged-payload",
            request_doc_id:"request-40", source:{kind:"authored", key:"answer"}, source_key:"authored:answer",
            writer:{kind:"request_execution", execution_generation:"generation"},
            payload:"", close:{kind:"closed", outcome:"complete", segments:1, stream_bytes:[1]},
            created_at:"2026-10-03T00:00:01Z"
        }) { _docID }
    }"#,
        )
        .await,
    )
    .await
    .unwrap();
    let conflict = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "paged-payload",
        Some("node"),
        Some("reader"),
        None,
        Some(1),
    )
    .await
    .unwrap();
    assert_eq!(conflict.canonical_dependencies.output_segments.len(), 2);
    assert!(matches!(
        project_canonical_message(
            &conflict.store.transcript_messages[0],
            &conflict.canonical_dependencies.output_segments,
            &[],
            &[],
        ),
        CanonicalMessageProjection::Invalid(
            gents_protocol::output::ReconstructionError::ConflictingClosures { .. }
        )
    ));
}

#[nuclei::test]
async fn multi_source_canonical_dependency_overflow_bails_before_later_waves() {
    use gents_store::config_client::{count_statements, ConfigAccess};

    let node = std::sync::Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(&node).await.expect("schemas");
    let mut closes = Vec::new();
    for source_key in ["part-a", "part-b", "part-c"] {
        let response = ConfigAccess::write_local(
            &node,
            "test.multi_source_overflow_close",
            &gents_store::test_support::filed_rows(&node, &format!(
                r#"mutation {{
                    segment: create_AgentOutputSegment(input: {{
                        node_did: "node", requester_did: "reader", session_id: "overflow-multi",
                        request_doc_id: "req-1", source: {{kind: "authored", key: "{source_key}"}}, source_key: "authored:{source_key}",
                        writer: {{kind: "request_execution", execution_generation: "generation"}},
                        ordinal: 0, runs: [{{stream: 0, bytes: 1, declaration: {{block_index: 0, part_index: 0, payload: {{kind: "text"}}}}}}],
                        payload: "x", close: {{kind: "closed", outcome: "complete", segments: 1, stream_bytes: [1]}},
                        created_at: "2026-10-03T00:00:00Z"
                    }}) {{ _docID }}
                }}"#
            )).await,
        )
        .await
        .expect("close segment");
        closes.push(
            response["data"]["segment"][0]["_docID"]
                .as_str()
                .expect("close id")
                .to_owned(),
        );
    }
    // Split 2,046 extra segments across part-a (1,023) and part-b (1,023) so
    // neither source exceeds 2,048 alone, while 3 closures + 1,023 + 1,023 =
    // 2,049 > 2,048 overflows in wave 1 before part-c (wave 2) is queried.
    for source_key in ["part-a", "part-b"] {
        for chunk_start in (1..=1_023usize).step_by(256) {
            let chunk_end = (chunk_start + 255).min(1_023);
            let rows: Vec<serde_json::Value> = (chunk_start..=chunk_end)
                .map(|ordinal| {
                    serde_json::json!({
                        "node_did": "node",
                        "requester_did": "reader",
                        "session_id": "overflow-multi",
                        "request_doc_id": "req-1",
                        "source": {"kind": "authored", "key": source_key},
                        "source_key": format!("authored:{source_key}"),
                        "writer": {"kind": "request_execution", "execution_generation": "generation"},
                        "ordinal": ordinal,
                        "payload": "x",
                        "created_at": "2026-10-03T00:00:00Z",
                    })
                })
                .collect();
            let input =
                gents_protocol::graphql::graphql_input_literal(&serde_json::Value::Array(rows))
                    .unwrap();
            ConfigAccess::write_local(
                &node,
                "test.multi_source_overflow_seed",
                &gents_store::test_support::filed_rows(
                    &node,
                    &format!(
                        "mutation {{ create_AgentOutputSegment(input: {input}) {{ _docID }} }}"
                    ),
                )
                .await,
            )
            .await
            .expect("seed extra segments");
        }
    }
    let blocks = closes
        .iter()
        .map(|close| {
            serde_json::json!({
                "type": "text",
                "text": {
                    "output": {"close_doc_id": close, "stream": 0},
                    "presentation": {"kind": "full"}
                }
            })
        })
        .collect::<Vec<_>>();
    let blocks_literal =
        gents_protocol::graphql::graphql_input_literal(&serde_json::Value::Array(blocks)).unwrap();
    ConfigAccess::write_local(
        &node,
        "test.multi_source_overflow_header",
        &gents_store::test_support::filed_rows(&node, &format!(
            r#"mutation {{
                create_AgentMessage(input: {{
                    message_key: "answer-1", session_id: "overflow-multi", node_did: "node", requester_did: "reader",
                    request_doc_id: "req-1", publication: {{kind: "request_execution", execution_generation: "generation"}},
                    outcome: "complete", sequence: 1, role: "assistant",
                    blocks: {blocks_literal},
                    created_at: "2026-10-03T00:00:00Z"
                }}) {{ _docID }}
            }}"#
        )).await,
    )
    .await
    .expect("header");

    let (result, counts) = count_statements(load_session_transcript_page_on(
        &fixture_view_access(&node),
        "overflow-multi",
        Some("node"),
        Some("reader"),
        None,
        Some(10),
    ))
    .await;
    let error = result.expect_err("split multi-source rows exceeding 2,048 must bail");
    assert!(
        error
            .to_string()
            .contains("exceeds bounded dependency read of 2048 rows"),
        "unexpected error: {error:#}"
    );
    let source_wave_queries = counts
        .statements()
        .filter(|(_, statement)| {
            statement.contains("AgentOutputSegment") && statement.contains("source_key:")
        })
        .count();
    assert_eq!(
        source_wave_queries, 2,
        "overflow in wave 1 must bail after 2 source waves without querying wave 2 (part-c); statements={:?}",
        counts.statements().collect::<Vec<_>>()
    );
}

#[nuclei::test]
async fn a_window_brings_results_delivered_after_its_cut_but_not_as_rows() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let created = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                r#"mutation { t: create_AgentToolCall(input: {
                tool_call_key: "results:tool", node_did: "did:test:node", session_id: "results",
                request_doc_id: "request-results", message_sequence: 2,
                tool_name: "list_files", tool_call_id: "call-1",
                status: "completed", lifecycle_state: "completed"
            }) { _docID } }"#,
            )
            .await,
        )
        .await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    let tool_doc_id = created.data.as_ref().expect("created tool")["t"][0]["_docID"]
        .as_str()
        .expect("tool doc id")
        .to_owned();
    let message = |alias: &str, key: &str, sequence: u32, role: &str, blocks: &str| {
        format!(
            r#"{alias}: create_AgentMessage(input: {{
                message_key: "{key}", session_id: "results", node_did: "did:test:node",
                requester_did: null, request_doc_id: "request-results",
                publication: {{kind: "request_execution", execution_generation: "test-generation"}},
                outcome: "complete", sequence: {sequence}, role: "{role}", blocks: {blocks},
                created_at: "2026-08-25T00:00:00Z"
            }}) {{ _docID }}"#
        )
    };
    let delivery = format!(
        r#"[{{type: "tool_result", tool_call_doc_id: "{tool_doc_id}", id: "result-1", call_id: "call-1", parts: []}}]"#
    );
    let messages = [
        message("m1", "results:prompt", 1, "user", "[]"),
        message("m2", "results:call", 2, "assistant", "[]"),
        message("m3", "results:delivery", 3, "user", &delivery),
        message("m4", "results:reply", 4, "assistant", "[]"),
    ]
    .join("\n");
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(&node, &format!("mutation {{ {messages} }}"))
                .await,
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);

    let cut = load_session_transcript_window_on(
        &fixture_view_access(&node),
        "results",
        Some("did:test:node"),
        None,
        TranscriptWindow::Before(3),
        Some(10),
    )
    .await
    .expect("cut before the delivery");
    let rows = cut
        .store
        .transcript_messages
        .iter()
        .map(|row| row.message.sequence)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(rows, std::collections::BTreeSet::from([1, 2]));
    assert_eq!(cut.store.tool_calls.len(), 1);
    assert_eq!(
        cut.result_messages
            .iter()
            .map(|row| row.message.message_key.as_str())
            .collect::<Vec<_>>(),
        ["results:delivery"]
    );

    let whole = load_session_transcript_window_on(
        &fixture_view_access(&node),
        "results",
        Some("did:test:node"),
        None,
        TranscriptWindow::Tip,
        Some(10),
    )
    .await
    .expect("whole session");
    assert!(whole.result_messages.is_empty());
}

/// Eleven tool deliveries follow every input, so one step of headers holds
/// fewer inputs than a page and the walk has to go on without them.
#[nuclei::test]
async fn sent_messages_walk_back_to_the_first_one_without_replies_or_deliveries() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .expect("node"),
    );
    ensure_runtime_schemas(node.as_ref())
        .await
        .expect("schemas");
    let delivery = r#"[{type: "tool_result", tool_call_doc_id: "tool", id: "result", call_id: "call", parts: []}]"#;
    let message = |session: &str, requester: &str, sequence: u32, role: &str, blocks: &str| {
        format!(
            r#"{session}{requester}{sequence}: create_AgentMessage(input: {{
                message_key: "{session}:{requester}:{sequence}", session_id: "{session}",
                node_did: "did:test:node", requester_did: "{requester}",
                publication: {{kind: "request_execution", execution_generation: "test-generation"}},
                outcome: "complete", sequence: {sequence}, role: "{role}", blocks: {blocks},
                created_at: "2026-08-25T00:00:00Z"
            }}) {{ _docID }}"#
        )
    };
    /* `long`: an input at 1, 14, 27 and so on, its deliveries, its reply */
    let turns = 60;
    let mut headers = Vec::new();
    for turn in 0..turns {
        let first = turn * 13 + 1;
        headers.push(message("long", "reader", first, "user", "[]"));
        for step in 1..=11 {
            headers.push(message("long", "reader", first + step, "user", delivery));
        }
        headers.push(message("long", "reader", first + 12, "assistant", "[]"));
    }
    /* `short`: more inputs in a row than one page holds */
    headers.extend((1..=100).map(|n| message("short", "reader", n, "user", "[]")));
    headers.push(message("other", "reader", 1, "user", "[]"));
    headers.push(message("short", "someone", 101, "user", "[]"));
    for batch in headers.chunks(200) {
        let response = node
            .execute(
                &gents_store::test_support::filed_rows(
                    &node,
                    &format!("mutation {{ {} }}", batch.join("\n")),
                )
                .await,
            )
            .await;
        assert!(!response.has_errors(), "{:?}", response.errors);
    }
    let access = fixture_view_access(&node);
    let read = |session: &'static str, before: Option<i64>| {
        let access = access.clone();
        async move {
            load_session_sent_messages_on(&access, session, "did:test:node", Some("reader"), before)
                .await
                .expect("sent messages")
        }
    };
    let sent = |page: &SessionTranscriptQueryPage| {
        let mut sequences = page
            .store
            .transcript_messages
            .iter()
            .map(|row| i64::from(row.message.sequence))
            .collect::<Vec<_>>();
        sequences.sort_unstable_by(|a, b| b.cmp(a));
        sequences
    };

    let mut walked = Vec::new();
    let mut before = None;
    let mut steps = 0;
    loop {
        let page = read("long", before).await;
        walked.extend(sent(&page));
        steps += 1;
        assert_eq!(page.covered.through, before.map(|before| before - 1));
        if page.source_exhausted {
            assert_eq!(page.covered.from, Some(0));
            break;
        }
        assert!(page.covered.from < before.or(Some(i64::MAX)));
        before = page.covered.from;
    }
    let inputs = (0..i64::from(turns)).rev().map(|turn| turn * 13 + 1);
    assert_eq!(walked, inputs.collect::<Vec<_>>());
    /* 720 user headers, 400 to a step */
    assert_eq!(steps, 2);

    let newest = read("short", None).await;
    assert_eq!(sent(&newest), (21..=100).rev().collect::<Vec<_>>());
    assert!(!newest.source_exhausted);
    assert_eq!(newest.covered.from, Some(21));
    let rest = read("short", newest.covered.from).await;
    assert_eq!(sent(&rest), (1..=20).rev().collect::<Vec<_>>());
    assert!(rest.source_exhausted);
}

#[nuclei::test]
async fn running_tool_pages_read_only_their_open_output_source() {
    use crate::client_projection::canonical_output::{
        project_canonical_live, LiveEvidence, LiveReadScope, LiveStream,
    };
    use gents_protocol::output::{
        live::{LiveView, OwnerLiveness},
        OutputSource, OutputWriter,
    };
    use gents_store::config_client::ConfigAccess;

    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    ensure_runtime_schemas(&node).await.unwrap();
    let response = ConfigAccess::write_local(
        &node,
        "test.live_tool_page",
        &gents_store::test_support::filed_rows(
            &node,
            r#"mutation {
        call: create_AgentToolCall(input: {
            tool_call_key:"running-tool", node_did:"node", requester_did:"reader",
            request_doc_id:"request", request_id:"request-id", session_id:"live-page",
            tool_call_id:"call", tool_name:"bash", message_sequence:1,
            spawned_by_tool_call_doc_id:"parent-call",
            status:"running", lifecycle_state:"running"
        }) { _docID }
    }"#,
        )
        .await,
    )
    .await
    .unwrap();
    let tool = response["data"]["call"][0]["_docID"].as_str().unwrap();
    for (owner, reader, source) in [
        ("node", "reader", tool),
        ("node", "other-reader", tool),
        ("other-node", "reader", tool),
        ("node", "reader", "unrelated-tool"),
    ] {
        ConfigAccess::write_local(&node, "test.live_tool_output", &gents_store::test_support::filed_rows(&node, &format!(r#"mutation {{
            create_AgentOutputSegment(input: {{
                node_did:"{}", requester_did:"{}", session_id:"live-page", request_doc_id:"request",
                source:{{kind:"tool_call", tool_call_doc_id:"{}"}}, source_key:"tool_call:{}",
                writer:{{kind:"tool_execution", tool_call_doc_id:"{}"}}, ordinal:0,
                runs:[{{stream:0, bytes:11, declaration:{{block_index:0, part_index:0, payload:{{kind:"tool_output"}}}}}}],
                payload:"live output", created_at:"2026-10-03T00:00:00Z"
            }}) {{ _docID }}
        }}"#, escape_graphql_string(owner), escape_graphql_string(reader), escape_graphql_string(source), escape_graphql_string(source), escape_graphql_string(source))).await).await.unwrap();
    }
    let page = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "live-page",
        Some("node"),
        Some("reader"),
        None,
        Some(10),
    )
    .await
    .unwrap();
    assert_eq!(page.store.tool_calls.len(), 1);
    assert_eq!(page.canonical_dependencies.output_segments.len(), 1);
    assert_eq!(page.query_count, 3);
    let source = OutputSource::ToolCall {
        tool_call_doc_id: tool.into(),
    };
    let writer = OutputWriter::ToolExecution {
        tool_call_doc_id: tool.into(),
    };
    let view = project_canonical_live(
        LiveReadScope {
            request_doc_id: "request",
            session_id: "live-page",
            node_did: "node",
            requester_did: Some("reader"),
        },
        LiveStream {
            source: &source,
            writer: &writer,
            message_id: None,
        },
        LiveEvidence {
            headers: &[],
            segments: &page.canonical_dependencies.output_segments,
            denied_headers: &[],
            denied_segments: &[],
            dependency_denials: &[],
        },
        OwnerLiveness {
            current_request: None,
            live_tools: vec![tool],
        },
        false,
        None,
    );
    let LiveView::Live { streams } = view else {
        panic!("running output was not projected: {view:?}");
    };
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].text, "live output");

    let tool_id = escape_graphql_string(tool);
    ConfigAccess::write_local(&node, "test.completed_spawn_output", &gents_store::test_support::filed_rows(&node, &format!(r#"mutation {{
        update_AgentToolCall(docID:"{tool_id}", input:{{
            lifecycle_state:"completed"
        }}) {{ _docID }}
        create_AgentOutputSegment(input:{{
            node_did:"node", requester_did:"reader", session_id:"live-page", request_doc_id:"request",
            source:{{kind:"tool_call", tool_call_doc_id:"{tool_id}"}}, source_key:"tool_call:{tool_id}",
            writer:{{kind:"tool_execution", tool_call_doc_id:"{tool_id}"}},
            payload:"", close:{{kind:"closed", outcome:"complete", segments:1, stream_bytes:[11]}},
            created_at:"2026-10-03T00:00:01Z"
        }}) {{ _docID }}
    }}"#)).await).await.unwrap();
    let retained = load_session_transcript_page_on(
        &fixture_view_access(&node),
        "live-page",
        Some("node"),
        Some("reader"),
        None,
        Some(10),
    )
    .await
    .unwrap();
    assert_eq!(
        retained.store.tool_calls[0]
            .spawned_by_tool_call_doc_id
            .as_deref(),
        Some("parent-call")
    );
    assert_eq!(retained.canonical_dependencies.output_segments.len(), 2);
    assert_eq!(retained.query_count, 3);
    let rows = &retained.canonical_dependencies.output_segments;
    let closing = rows.iter().find(|row| row.segment.close.is_some()).unwrap();
    let observed = rows
        .iter()
        .map(
            |row| gents_protocol::output::reconstruction::ObservedSegment {
                doc_id: &row.doc_id,
                segment: &row.segment,
            },
        )
        .collect::<Vec<_>>();
    let output = gents_protocol::output::reconstruction::reconstruct_stream(
        &observed,
        &[],
        &[],
        &gents_protocol::output::PayloadRef {
            close_doc_id: closing.doc_id.clone(),
            stream: 0,
        },
    )
    .unwrap();
    assert_eq!(output.text, "live output");
}
