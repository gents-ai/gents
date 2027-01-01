use gents_protocol::document_query::{
    fields::{
        agent_request as request, agent_tool_call as tool, compaction_entry as compaction,
        provider_context_reduction as reduction,
    },
    Create, Input,
};
use gents_protocol::output::rows::{
    output_segment_create_variables, transcript_message_create_variables,
    CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
};
use gents_protocol::output::{
    MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource, OutputWriter,
    SourceClose, TranscriptMessage,
};
use gents_protocol::session::SessionScope;
use gents_protocol::views::View as _;
use gents_session::views::reductions::ReductionRows;
use gents_session::views::requests::RequestRows;
use gents_session::views::transcript::{
    CompactionRows, MessageIdentities, MessageRows, MessageSequences, Scope, SegmentRows,
    SequenceRange, ToolCallRows, ToolSequences,
};
use gents_store::config_client::{count_statements, ConfigAccess};
use gents_store::identity::{GrantSet, NodeIdentity};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Window {
    All,
    Before,
    At,
    After,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Inference,
    Title,
    Tool,
    Authored,
}

fn source(kind: Source, same: bool) -> OutputSource {
    let number = if same { 1 } else { 2 };
    match kind {
        Source::Inference => OutputSource::ProviderTurn {
            scope: "inference.1".parse().unwrap(),
            turn_index: number,
            attempt: 0,
        },
        Source::Title => OutputSource::ProviderTurn {
            scope: "title.1".parse().unwrap(),
            turn_index: number,
            attempt: 0,
        },
        Source::Tool => OutputSource::ToolCall {
            tool_call_doc_id: format!("tool-{number}"),
        },
        Source::Authored => OutputSource::Authored {
            key: format!("authored-{number}"),
        },
    }
}

#[nuclei::test]
async fn transcript_views_match_model_on_served_node() -> anyhow::Result<()> {
    let db = gents_store::test_support::TestStore::start(
        "transcript-views",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let owner = ConfigAccess::local_as(db.node.clone(), db.node_identity.did().parse()?);
    let reader = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("transcript-view-reader")
    })
    .await;
    let stranger = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("transcript-view-stranger")
    })
    .await;
    let reader_did = reader.did().parse()?;
    GrantSet::OperatorUser.grant(&owner, &reader_did).await?;
    GrantSet::OperatorUser
        .grant(&owner, &stranger.did().parse()?)
        .await?;
    let session_blind = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("transcript-view-session-blind")
    })
    .await;
    let session_blind_did = session_blind.did().parse()?;
    GrantSet::OperatorUser
        .grant(&owner, &session_blind_did)
        .await?;
    let mut children = Vec::new();
    for sequence in 1..=3 {
        let message = TranscriptMessage {
            message_key: format!("view-message-{sequence}"),
            session_id: "view-session".into(),
            node_did: db.node_identity.did().into(),
            requester_did: Some(reader.did().into()),
            request_doc_id: Some("view-request".into()),
            publication: MessagePublication::RequestExecution {
                execution_generation: "view-generation".into(),
            },
            outcome: OutputOutcome::Complete,
            sequence,
            role: MessageRole::User,
            native_id: None,
            native_request_id: None,
            blocks: Vec::new(),
            created_at: "2026-11-12T00:00:00Z".into(),
        };
        let response = owner
            .write_with_variables(
                "test.transcript_views.message",
                CREATE_AGENT_MESSAGE_MUTATION,
                &gents_store::test_support::filed_create_variables_as(
                    &owner,
                    CREATE_AGENT_MESSAGE_MUTATION,
                    transcript_message_create_variables(&message)?,
                )
                .await,
            )
            .await?;
        let doc = gents_store::graphql::created_doc_id(&response, "AgentMessage")?;
        owner
            .add_actor_relationship("AgentMessage", &doc, "reader", &reader_did)
            .await?;
        children.push(("AgentMessage", doc));
    }
    let mut segment_ids = Vec::new();
    let segment_sources = [
        source(Source::Inference, true),
        source(Source::Title, true),
        source(Source::Tool, true),
        source(Source::Authored, true),
        OutputSource::ProviderTurn {
            scope: "inference.1".parse()?,
            turn_index: 1,
            attempt: 1,
        },
        OutputSource::ToolEffectArguments {
            tool_call_doc_id: "tool-1".into(),
        },
    ];
    for segment_source in &segment_sources {
        let segment = OutputSegment {
            node_did: db.node_identity.did().into(),
            requester_did: Some(reader.did().into()),
            session_id: "view-session".into(),
            request_doc_id: "view-request".into(),
            source: segment_source.clone(),
            writer: OutputWriter::RequestExecution {
                execution_generation: "view-generation".into(),
            },
            ordinal: None,
            runs: Vec::new(),
            stream_bytes_after: None,
            payload: String::new(),
            close: Some(SourceClose::Retracted),
            created_at: "2026-11-12T00:00:00Z".into(),
        };
        let response = owner
            .write_with_variables(
                "test.transcript_views.segment",
                CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                &gents_store::test_support::filed_create_variables_as(
                    &owner,
                    CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                    output_segment_create_variables(&segment)?,
                )
                .await,
            )
            .await?;
        let doc = gents_store::graphql::created_doc_id(&response, "AgentOutputSegment")?;
        owner
            .add_actor_relationship("AgentOutputSegment", &doc, "reader", &reader_did)
            .await?;
        children.push(("AgentOutputSegment", doc.clone()));
        segment_ids.push(doc);
    }
    let session_doc =
        gents_store::test_support::bare_session(&db.node, db.node_identity.did(), "view-session")
            .await;
    owner
        .add_actor_relationship("AgentSession", &session_doc, "reader", &reader_did)
        .await?;
    let tool = Create::new(
        Input::new()
            .set(tool::TOOL_CALL_KEY, "view-tool")
            .set(tool::NODE_DID, db.node_identity.did())
            .set(tool::FILED_UNDER_ID, &session_doc)
            .set(tool::SESSION_ID, "view-session")
            .set(tool::REQUESTER_DID, reader.did())
            .set(tool::REQUEST_DOC_ID, "view-request")
            .set(tool::MESSAGE_SEQUENCE, 2_i64),
    )
    .render();
    let compaction = Create::new(
        Input::new()
            .set(compaction::COMPACTION_KEY, "view-compaction")
            .set(compaction::NODE_DID, db.node_identity.did())
            .set(compaction::FILED_UNDER_ID, &session_doc)
            .set(compaction::SESSION_ID, "view-session")
            .set(compaction::REQUESTER_DID, reader.did())
            .set(compaction::REQUEST_DOC_ID, "view-request")
            .set(compaction::SEQUENCE, 2_i64),
    )
    .render();
    let reduction = Create::new(
        Input::new()
            .set(reduction::REDUCTION_KEY, "view-reduction")
            .set(reduction::NODE_DID, db.node_identity.did())
            .set(reduction::FILED_UNDER_ID, &session_doc)
            .set(reduction::SESSION_ID, "view-session")
            .set(reduction::REQUESTER_DID, reader.did())
            .set(reduction::REQUEST_ID, "view-request-id")
            .set(reduction::REQUEST_DOC_ID, "view-request")
            .set(reduction::REQUEST_COMMIT_CID, "view-commit")
            .set(reduction::REDUCTION_INDEX, 0_i64)
            .set(reduction::TURN_INDEX, 0_i64)
            .set(reduction::SOURCE_BOUNDARY_JSON, "{}")
            .set(reduction::COMPACTED_PREFIX_JSON, "[]")
            .set(reduction::RETAINED_SUFFIX_JSON, "[]")
            .set(reduction::PAIR_CLOSED, true)
            .set(reduction::CHECKPOINT_MESSAGES_JSON, "[]")
            .set(reduction::REPLAY_ASSOCIATIONS_JSON, "{}")
            .set(reduction::SUMMARY, "view summary")
            .set(reduction::MESSAGES_COMPACTED, 0_i64)
            .set(reduction::ORIGINAL_TOKENS, 0_i64)
            .set(reduction::COMPACTED_TOKENS, 0_i64)
            .set(reduction::CREATED_AT, "2026-11-12T00:00:00Z"),
    )
    .render();
    let request = Create::new(
        Input::new()
            .set(request::REQUEST_ID, "view-request-id")
            .set(request::NODE_DID, db.node_identity.did())
            .set(request::FILED_UNDER_ID, &session_doc)
            .set(request::SESSION_ID, "view-session")
            .set(request::REQUESTER_DID, reader.did())
            .set(request::PURPOSE, "normal"),
    )
    .render();
    for (collection, create) in [
        ("AgentRequest", request),
        ("AgentToolCall", tool),
        ("CompactionEntry", compaction),
        ("ProviderContextReduction", reduction),
    ] {
        let response = owner
            .write_rendered("test.transcript_views.context", &create)
            .await?;
        let doc = gents_store::graphql::created_doc_id(&response, collection)?;
        owner
            .add_actor_relationship(collection, &doc, "reader", &reader_did)
            .await?;
        children.push((collection, doc));
    }
    for (collection, doc) in &children {
        owner
            .add_actor_relationship(collection, doc, "reader", &session_blind_did)
            .await?;
    }
    let scope = Scope::Session(SessionScope {
        node_did: db.node_identity.did().into(),
        session_id: "view-session".into(),
        requester_did: Some(reader.did().into()),
    });
    let http = db.client_access(&reader);
    let denied = db.client_access(&stranger);
    let visibility = gents_lean_vocab::families::transcript_views_visible::cases();
    assert_eq!(visibility.len(), 32);
    for case in visibility {
        let input = &case.input;
        let mut view = MessageRows::new(Scope::Session(SessionScope {
            node_did: if input.same_node {
                db.node_identity.did().into()
            } else {
                "other-node".into()
            },
            session_id: if input.same_session {
                "view-session".into()
            } else {
                "other-session".into()
            },
            requester_did: Some(if input.same_requester {
                reader.did().into()
            } else {
                stranger.did().into()
            }),
        }));
        view.message_key = Some("view-message-2".into());
        view.request_doc_ids = Some(vec![if input.same_request {
            "view-request".into()
        } else {
            "other-request".into()
        }]);
        let access = if input.readable { &http } else { &denied };
        case.check(!access.read_view(&view).await?.is_empty());
        let mut segments = SegmentRows::new(view.scope.clone());
        segments.document_ids = Some(vec![segment_ids[0].clone()]);
        segments.request_doc_ids = view.request_doc_ids.clone();
        case.check(!access.read_view(&segments).await?.is_empty());
        let mut tools = ToolCallRows::new(view.scope.clone());
        tools.request_doc_ids = view.request_doc_ids.clone();
        case.check(!access.read_view(&tools).await?.is_empty());
        let mut compactions = CompactionRows::new(view.scope.clone());
        compactions.request_doc_ids = view.request_doc_ids.clone();
        case.check(!access.read_view(&compactions).await?.is_empty());
        let mut reductions = ReductionRows::new(view.scope.clone());
        reductions.request_doc_ids = view.request_doc_ids.clone();
        case.check(!access.read_view(&reductions).await?.is_empty());
    }
    let windows = gents_lean_vocab::families::transcript_views_window::cases::<Window>();
    assert_eq!(windows.len(), 4);
    for case in windows {
        let mut view = MessageRows::new(scope.clone());
        view.sequence = match case.input.selection {
            Window::All => SequenceRange::All,
            Window::Before => SequenceRange::Before(2),
            Window::At => SequenceRange::At(2),
            Window::After => SequenceRange::After(2),
        };
        let rows = http.read_view(&view).await?;
        case.check(
            rows.into_iter()
                .map(|row| u64::from(row.message.sequence))
                .collect(),
        );
    }
    let sources = gents_lean_vocab::families::transcript_views_source_visible::cases::<Source>();
    assert_eq!(sources.len(), 16);
    for case in sources {
        let input = &case.input;
        let index = match input.source {
            Source::Inference => 0,
            Source::Title => 1,
            Source::Tool => 2,
            Source::Authored => 3,
        };
        let mut view = SegmentRows::new(scope.clone());
        view.document_ids = Some(vec![segment_ids[index].clone()]);
        view.sources = vec![source(input.source, input.same_source)];
        view.provider_live_only = input.live_only;
        case.check(!http.read_view(&view).await?.is_empty());
    }
    // A page knows the source but not all its physical ids. A turn index
    // alone also matches titles and retries, a tool id also matches audit data.
    for (expected, id) in segment_sources.iter().zip(&segment_ids) {
        let mut view = SegmentRows::new(scope.clone());
        view.request_doc_ids = Some(vec!["view-request".into()]);
        view.sources = vec![expected.clone()];
        let rows = http.read_view(&view).await?;
        assert_eq!(rows.len(), 1, "source {expected:?}");
        assert_eq!(&rows[0].doc_id, id);
        assert!(denied.read_view(&view).await?.is_empty());
    }
    let blind = db.client_access(&session_blind);
    for (collection, _) in &children {
        let readable = blind
            .execute(&format!(
                r#"{{ {collection}(filter: {{ session_id: {{ _eq: "view-session" }} }}) {{ _docID }} }}"#
            ))
            .await?;
        assert!(
            !readable["data"][collection].as_array().unwrap().is_empty(),
            "the reader may read {collection} itself"
        );
    }
    session_scoped_read(&http, &blind, &MessageRows::new(scope.clone())).await?;
    session_scoped_read(
        &http,
        &blind,
        &MessageIdentities(MessageRows::new(scope.clone())),
    )
    .await?;
    session_scoped_read(
        &http,
        &blind,
        &MessageSequences(MessageRows::new(scope.clone())),
    )
    .await?;
    session_scoped_read(&http, &blind, &SegmentRows::new(scope.clone())).await?;
    session_scoped_read(&http, &blind, &ToolCallRows::new(scope.clone())).await?;
    session_scoped_read(
        &http,
        &blind,
        &ToolSequences(ToolCallRows::new(scope.clone())),
    )
    .await?;
    session_scoped_read(&http, &blind, &CompactionRows::new(scope.clone())).await?;
    session_scoped_read(&http, &blind, &ReductionRows::new(scope.clone())).await?;
    session_scoped_read(&http, &blind, &RequestRows::new(scope.clone())).await?;
    db.node.shutdown().await?;
    Ok(())
}

/// A session-scoped view is one statement: it returns the rows to a reader of their session
/// and none to one who may read the rows but not that session.
async fn session_scoped_read<V>(
    granted: &ConfigAccess,
    blind: &ConfigAccess,
    view: &V,
) -> anyhow::Result<()>
where
    V: gents_protocol::views::View,
{
    for (access, visible) in [(granted, true), (blind, false)] {
        let (rows, statements) = count_statements(access.read_view(view)).await;
        let name = std::any::type_name::<V>();
        assert_eq!(!rows?.is_empty(), visible, "{name}");
        assert_eq!(statements.statements().count(), 1, "{name}");
    }
    Ok(())
}

/// The documents the joined side of an `@explain(type: execute)` plan fetched.
fn joined_fetches(plan: &serde_json::Value, joined: bool) -> u64 {
    match plan {
        serde_json::Value::Object(node) => node
            .iter()
            .map(|(key, value)| match value.as_u64() {
                Some(fetched) if joined && key == "docFetches" => fetched,
                _ => joined_fetches(value, joined || key == "subType"),
            })
            .sum(),
        serde_json::Value::Array(nodes) => {
            nodes.iter().map(|node| joined_fetches(node, joined)).sum()
        }
        _ => 0,
    }
}

/// A source read is bounded by what it names: one session, and the segments of its source
/// among the request's others of the same kind.
#[nuclei::test]
async fn a_source_read_loads_only_its_session_and_its_source() -> anyhow::Result<()> {
    let db = gents_store::test_support::TestStore::start(
        "transcript-source-read",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node_did = db.node_identity.did();
    for session in 0..8 {
        gents_store::test_support::bare_session(&db.node, node_did, &format!("other-{session}"))
            .await;
    }
    let access = ConfigAccess::local_as(db.node.clone(), node_did.parse()?);
    let turn = |turn_index| -> anyhow::Result<OutputSource> {
        Ok(OutputSource::ProviderTurn {
            scope: "inference.1".parse()?,
            turn_index,
            attempt: 0,
        })
    };
    let tool = |id: &str| OutputSource::ToolCall {
        tool_call_doc_id: id.into(),
    };
    let authored = |key: &str| OutputSource::Authored { key: key.into() };
    let sources = [
        turn(1)?,
        turn(2)?,
        tool("tool-1"),
        tool("tool-2"),
        OutputSource::ToolEffectArguments {
            tool_call_doc_id: "tool-1".into(),
        },
        authored("first"),
        authored("second"),
    ];
    for source in &sources {
        let segment = OutputSegment {
            node_did: node_did.into(),
            requester_did: None,
            session_id: "read-session".into(),
            request_doc_id: "read-request".into(),
            source: source.clone(),
            writer: OutputWriter::RequestExecution {
                execution_generation: "read-generation".into(),
            },
            ordinal: None,
            runs: Vec::new(),
            stream_bytes_after: None,
            payload: String::new(),
            close: Some(SourceClose::Retracted),
            created_at: "2026-11-12T00:00:00Z".into(),
        };
        access
            .write_with_variables(
                "test.transcript_views.source_read",
                CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                &gents_store::test_support::filed_create_variables_as(
                    &access,
                    CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                    output_segment_create_variables(&segment)?,
                )
                .await,
            )
            .await?;
    }
    let mut view = SegmentRows::new(Scope::Session(SessionScope {
        node_did: node_did.into(),
        session_id: "read-session".into(),
        requester_did: None,
    }));
    view.request_doc_ids = Some(vec!["read-request".into()]);
    let mut reads = sources
        .iter()
        .map(|source| (vec![source.clone()], 1))
        .collect::<Vec<_>>();
    reads.push((vec![tool("tool-2"), authored("first")], 2));
    for (named, matching) in reads {
        view.sources = named;
        let read = view.query(node_did).render();
        let plan = access
            .execute_with_variables(
                &read
                    .document
                    .replacen(") {", ") @explain(type: execute) {", 1),
                &read.variables,
            )
            .await?;
        let joined = joined_fetches(&plan, false);
        assert_eq!(joined, 1, "{:?}: {plan}", view.sources);
        // DefraDB narrows the index by one source only; several share the request's range.
        if view.sources.len() == 1 {
            let segments = joined_fetches(&plan, true) - joined;
            assert_eq!(segments, matching, "{:?}: {plan}", view.sources);
        }
        let (rows, statements) = count_statements(access.read_view(&view)).await;
        assert_eq!(rows?.len() as u64, matching);
        assert_eq!(statements.statements().count(), 1, "{:?}", view.sources);
    }
    let other = gents_store::test_support::bare_session(&db.node, node_did, "other-0").await;
    let spoofed = authored("spoofed");
    let segment = OutputSegment {
        node_did: node_did.into(),
        requester_did: None,
        session_id: "read-session".into(),
        request_doc_id: "read-request".into(),
        source: spoofed.clone(),
        writer: OutputWriter::RequestExecution {
            execution_generation: "read-generation".into(),
        },
        ordinal: None,
        runs: Vec::new(),
        stream_bytes_after: None,
        payload: String::new(),
        close: Some(SourceClose::Retracted),
        created_at: "2026-11-12T00:00:00Z".into(),
    };
    let mut variables = output_segment_create_variables(&segment)?;
    variables["input"]["_filed_underID"] = other.into();
    access
        .write_with_variables(
            "test.transcript_views.spoofed",
            CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
            &variables,
        )
        .await?;
    view.sources = vec![spoofed];
    assert!(access.read_view(&view).await?.is_empty());
    // The live tail of a session names no source, only the provider's inference turns.
    view.sources.clear();
    view.provider_live_only = true;
    let read = view.query(node_did).render();
    let plan = access
        .execute_with_variables(
            &read
                .document
                .replacen(") {", ") @explain(type: execute) {", 1),
            &read.variables,
        )
        .await?;
    assert_eq!(joined_fetches(&plan, false), 1, "{plan}");
    let segments = joined_fetches(&plan, true) - 1;
    assert_eq!(
        segments, 2,
        "the provider's turns alone are fetched: {plan}"
    );
    assert_eq!(access.read_view(&view).await?.len(), 2);
    db.node.shutdown().await?;
    Ok(())
}
