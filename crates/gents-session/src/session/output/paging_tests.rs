use std::sync::Arc;

use super::reader::{load_canonical_message_in_txn, load_canonical_payload_in_txn};
use gents_protocol::output::rows::{
    output_segment_create_variables, transcript_message_create_variables,
    CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
};
use gents_protocol::output::*;
use gents_store::config_client::ConfigAccess;
use gents_store::test_support::{bare_session, filed_under};

fn scope(node_did: &str) -> gents_protocol::output::rows::RequestOutputScope<'_> {
    gents_protocol::output::rows::RequestOutputScope {
        node_did,
        session_id: "paged-canonical-session",
        request_doc_id: "paged-canonical-request",
    }
}

#[nuclei::test]
async fn payload_reads_cross_pages_and_heed_only_segments_filed_under_the_session() {
    let builder = nuclei::task::spawn_blocking(gents_store::test_support::node_builder).await;
    let node = Arc::new(builder.build().await.unwrap());
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    let did = node.node_identity_did().unwrap().to_owned();
    let session = bare_session(&node, &did, "paged-canonical-session").await;
    let other = bare_session(&node, &did, "other-session").await;
    let source = OutputSource::Authored {
        key: "paged-canonical".into(),
    };
    let segment = OutputSegment {
        node_did: did.clone(),
        requester_did: None,
        session_id: "paged-canonical-session".into(),
        request_doc_id: "paged-canonical-request".into(),
        source: source.clone(),
        writer: OutputWriter::RequestExecution {
            execution_generation: "paged-generation".into(),
        },
        ordinal: Some(0),
        runs: vec![SegmentRun {
            stream: 0,
            bytes: 1,
            declaration: Some(StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::Text,
            }),
        }],
        stream_bytes_after: None,
        payload: "x".into(),
        close: None,
        created_at: "2026-10-24T00:00:00Z".into(),
    };
    let (header_id, close_id) =
        ConfigAccess::transact_local_write(&node, None, "test.output.seed_pages", |txn| {
            let (segment, session) = (&segment, &session);
            Box::pin(async move {
                let mut close_id = String::new();
                for ordinal in 0..129 {
                    let mut row = segment.clone();
                    row.ordinal = Some(ordinal);
                    if ordinal != 0 {
                        row.runs[0].declaration = None;
                    }
                    if ordinal == 128 {
                        row.close = Some(SourceClose::Closed {
                            outcome: OutputOutcome::Complete,
                            segments: 129,
                            stream_bytes: vec![129],
                        });
                    }
                    let response = txn
                        .execute_with_variables(
                            CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                            &filed_under(&output_segment_create_variables(&row)?["input"], session),
                        )
                        .await?;
                    close_id =
                        gents_store::graphql::created_doc_id(&response, "AgentOutputSegment")?;
                }
                let header = TranscriptMessage {
                    native_request_id: None,
                    message_key: "paged-canonical".into(),
                    session_id: segment.session_id.clone(),
                    node_did: segment.node_did.clone(),
                    requester_did: None,
                    request_doc_id: Some(segment.request_doc_id.clone()),
                    publication: MessagePublication::RequestExecution {
                        execution_generation: "paged-generation".into(),
                    },
                    outcome: OutputOutcome::Complete,
                    sequence: 1,
                    role: MessageRole::User,
                    native_id: None,
                    blocks: vec![MessageBlock::Text {
                        text: PresentedPayload {
                            output: PayloadRef {
                                close_doc_id: close_id.clone(),
                                stream: 0,
                            },
                            presentation: PayloadPresentation::Full,
                        },
                    }],
                    created_at: segment.created_at.clone(),
                };
                let response = txn
                    .execute_with_variables(
                        CREATE_AGENT_MESSAGE_MUTATION,
                        &filed_under(
                            &transcript_message_create_variables(&header)?["input"],
                            session,
                        ),
                    )
                    .await?;
                Ok::<_, anyhow::Error>((
                    gents_store::graphql::created_doc_id(&response, "AgentMessage")?,
                    close_id,
                ))
            })
        })
        .await
        .unwrap();
    let reference = PayloadRef {
        close_doc_id: close_id,
        stream: 0,
    };
    let reads_its_own_pages = async || {
        ConfigAccess::transact_local_readonly(&node, None, "test.output.read_pages", |txn| {
            let (header_id, reference, did, source) = (&header_id, &reference, &did, &source);
            Box::pin(async move {
                let (_, message) = load_canonical_message_in_txn(txn, header_id, did, None).await?;
                assert_eq!(
                    message,
                    gents_protocol::message::Message::User {
                        content: vec![gents_protocol::message::UserContent::Text(
                            gents_protocol::message::Text {
                                text: "x".repeat(129)
                            }
                        )]
                    }
                );
                let payload =
                    load_canonical_payload_in_txn(txn, scope(did), None, reference, source).await?;
                assert_eq!(payload.text, "x".repeat(129));
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    };
    let conflict = async |filed: &str| {
        ConfigAccess::transact_local_write(&node, None, "test.output.conflicting_segment", |txn| {
            let mut conflict = segment.clone();
            conflict.payload = "y".into();
            Box::pin(async move {
                txn.execute_with_variables(
                    CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                    &filed_under(&output_segment_create_variables(&conflict)?["input"], filed),
                )
                .await
                .map(|_| ())
                .map_err(anyhow::Error::from)
            })
        })
        .await
        .unwrap();
    };
    reads_its_own_pages().await;
    conflict(&other).await;
    reads_its_own_pages().await;
    conflict(&session).await;
    ConfigAccess::transact_local_readonly(&node, None, "test.output.reject_conflict", |txn| {
        let (header_id, reference, did, source) = (&header_id, &reference, &did, &source);
        Box::pin(async move {
            assert!(load_canonical_message_in_txn(txn, header_id, did, None)
                .await
                .is_err());
            assert!(
                load_canonical_payload_in_txn(txn, scope(did), None, reference, source)
                    .await
                    .is_err()
            );
            Ok::<_, anyhow::Error>(())
        })
    })
    .await
    .unwrap();
    node.shutdown().await.expect("shut down test node");
}
