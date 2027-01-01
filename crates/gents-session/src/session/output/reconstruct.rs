use anyhow::Context as _;
use anyhow::Result;
use gents_protocol::output::reconstruction::{
    fork_copy_observations, reconstruct_message, ObservedSegment,
};
use gents_protocol::output::OutputSource;
use rapidhash::{HashSetExt, RapidHashSet};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::access::{rows_value, ReadAccess, ReadCache, RequestKey, RequestOutputRows};
use super::headers::{load_header, validate_origin_chain, OriginWalk};
use super::ReconstructedScopedMessage;
#[cfg(any(test, feature = "test-fixtures"))]
use super::{record_request_output_scan, SOURCE_OUTPUT_QUERIES};
use gents_protocol::output::rows::{
    decode_output_segment_row, decode_scoped_request_output_segments,
    filed_request_output_segments_query, RequestOutputScope, AGENT_OUTPUT_SEGMENT_FIELDS,
};

async fn scan_request_rows(
    access: ReadAccess<'_, '_>,
    request: RequestOutputScope<'_>,
    requester_did: Option<&str>,
) -> Result<Arc<RequestOutputRows>> {
    #[cfg(any(test, feature = "test-fixtures"))]
    record_request_output_scan();
    let response = access
        .query(
            &filed_request_output_segments_query(request),
            "load_output_source",
        )
        .await?;
    let rows = decode_scoped_request_output_segments(
        rows_value(&response, "AgentOutputSegment")?,
        request.node_did,
        Some(request.session_id),
        requester_did,
    )?;
    Ok(Arc::new(RequestOutputRows::from(rows)))
}

fn request_key(request: RequestOutputScope<'_>) -> RequestKey {
    (
        request.session_id.to_owned(),
        request.request_doc_id.to_owned(),
    )
}

pub(super) async fn cached_request_rows(
    access: ReadAccess<'_, '_>,
    request: RequestOutputScope<'_>,
    requester_did: Option<&str>,
    cache: &mut ReadCache,
) -> Result<Arc<RequestOutputRows>> {
    let key = request_key(request);
    if let Some(rows) = cache.requests.get(&key) {
        return Ok(Arc::clone(rows));
    }
    let rows = scan_request_rows(access, request, requester_did).await?;
    cache.requests.insert(key, Arc::clone(&rows));
    Ok(rows)
}

async fn request_rows(
    access: ReadAccess<'_, '_>,
    request: RequestOutputScope<'_>,
    requester_did: Option<&str>,
    cache: &ReadCache,
    local: &mut BTreeMap<RequestKey, Arc<RequestOutputRows>>,
) -> Result<Arc<RequestOutputRows>> {
    let key = request_key(request);
    if let Some(rows) = cache.requests.get(&key).or_else(|| local.get(&key)) {
        return Ok(Arc::clone(rows));
    }
    let rows = scan_request_rows(access, request, requester_did).await?;
    local.insert(key, Arc::clone(&rows));
    Ok(rows)
}

pub(super) async fn source_rows(
    access: ReadAccess<'_, '_>,
    request: RequestOutputScope<'_>,
    source: &OutputSource,
    requester_did: Option<&str>,
) -> Result<Vec<gents_protocol::output::rows::OutputSegmentRow>> {
    #[cfg(any(test, feature = "test-fixtures"))]
    let _ = SOURCE_OUTPUT_QUERIES
        .try_with(|queries| queries.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let query = gents_protocol::output::rows::source_output_segments_query(request, source)?;
    let response = access.query(&query, "load_output_source").await?;
    let rows = decode_scoped_request_output_segments(
        rows_value(&response, "AgentOutputSegment")?,
        request.node_did,
        Some(request.session_id),
        requester_did,
    )?
    .into_iter()
    .filter(|row| row.segment.source == *source)
    .collect::<Vec<_>>();
    #[cfg(any(test, feature = "test-fixtures"))]
    super::record_source_read(
        rows.len(),
        rows.iter().map(|row| row.segment.payload.len()).sum(),
    );
    Ok(rows)
}

pub(super) async fn segment_document(
    access: ReadAccess<'_, '_>,
    doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<gents_protocol::output::rows::OutputSegmentRow> {
    let query =
        gents_protocol::output::rows::output_segment_document_query(node_did, session_id, doc_id);
    let response = access.query(&query, "load_output_segment_document").await?;
    let values = rows_value(&response, "AgentOutputSegment")?;
    let mut rows =
        decode_scoped_request_output_segments(values, node_did, Some(session_id), requester_did)?;
    anyhow::ensure!(
        rows.len() == 1,
        "canonical output segment {doc_id} has no unique authorized row"
    );
    #[cfg(any(test, feature = "test-fixtures"))]
    super::record_source_read(1, rows[0].segment.payload.len());
    Ok(rows.remove(0))
}

/// Load output segments for the pass's referenced request documents
/// through the indexed request field, in chunks. The per-pass cache still
/// owns freshness: if reconstruction detects an incomplete reused scan, its
/// existing retry evicts and rereads that request alone.
pub(super) async fn preload_request_output_segments(
    access: ReadAccess<'_, '_>,
    request_doc_ids: &[String],
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    cache: &mut ReadCache,
) -> Result<()> {
    let filed_under = gents_protocol::session::filed_under_filter(node_did, session_id);
    let distinct = request_doc_ids
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    for chunk in
        distinct.chunks(gents_inference::rendered_request::commits::FIELD_COMMIT_ALIAS_BATCH)
    {
        let filter = chunk
            .iter()
            .map(|request_doc_id| {
                format!(
                    r#""{}""#,
                    gents_store::graphql::escape_graphql_string(request_doc_id)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _in: [{filter}] }}, {filed_under} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"#
        );
        #[cfg(any(test, feature = "test-fixtures"))]
        record_request_output_scan();
        let response = access
            .query(&query, "preload_canonical_replay_output_segments")
            .await?;
        let rows = decode_scoped_request_output_segments(
            rows_value(&response, "AgentOutputSegment")?,
            node_did,
            Some(session_id),
            requester_did,
        )?;
        let allowed = chunk.iter().cloned().collect::<BTreeSet<_>>();
        let mut grouped: BTreeMap<String, Vec<gents_protocol::output::rows::OutputSegmentRow>> =
            BTreeMap::new();
        for row in rows {
            anyhow::ensure!(
                allowed.contains(&row.segment.request_doc_id),
                "canonical replay output batch returned an unrequested physical request"
            );
            grouped
                .entry(row.segment.request_doc_id.clone())
                .or_default()
                .push(row);
        }
        for request_doc_id in chunk {
            cache.requests.insert(
                (session_id.to_owned(), request_doc_id.clone()),
                Arc::new(RequestOutputRows::from(
                    grouped.remove(request_doc_id).unwrap_or_default(),
                )),
            );
        }
    }
    Ok(())
}

/// `session_id` is the session of the header that first published these
/// references; its records are filed there.
struct ReferencedSegments {
    rows: Vec<gents_protocol::output::rows::OutputSegmentRow>,
    reused: BTreeSet<RequestKey>,
}

async fn load_referenced_segments(
    access: ReadAccess<'_, '_>,
    header: &gents_protocol::output::rows::TranscriptMessageRow,
    request_hint: Option<&str>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    cache: &mut ReadCache,
) -> Result<ReferencedSegments> {
    let requester = requester_did
        .map(|did| format!(r#""{}""#, gents_store::graphql::escape_graphql_string(did)))
        .unwrap_or_else(|| "null".into());
    let filed_under = gents_protocol::session::filed_under_filter(node_did, session_id);
    let scope = |request_doc_id| RequestOutputScope {
        node_did,
        session_id,
        request_doc_id,
    };
    let close_ids = header
        .message
        .payload_references()
        .into_iter()
        .map(|reference| reference.close_doc_id.clone())
        .collect::<BTreeSet<_>>();
    let mut local = BTreeMap::new();
    let hinted = match request_hint {
        Some(request) if !cache.source_reads && !close_ids.is_empty() => {
            Some(request_rows(access, scope(request), requester_did, cache, &mut local).await?)
        }
        _ => None,
    };
    let mut closures = Vec::new();
    for close_id in close_ids {
        let found = hinted
            .iter()
            .flat_map(|rows| rows.with_doc_id(&close_id))
            .cloned()
            .collect::<Vec<_>>();
        if !found.is_empty() {
            closures.extend(found);
            continue;
        }
        let query = format!(
            r#"{{ AgentOutputSegment(filter: {{ _docID: {{ _eq: "{}" }}, node_did: {{ _eq: "{}" }}, requester_did: {{ _eq: {requester} }}, {filed_under} }}, limit: 2) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"#,
            gents_store::graphql::escape_graphql_string(&close_id),
            gents_store::graphql::escape_graphql_string(node_did)
        );
        let response = access.query(&query, "load_output_closure").await?;
        let rows = rows_value(&response, "AgentOutputSegment")?;
        closures.extend(
            rows.iter()
                .map(|row| decode_output_segment_row(row).map_err(anyhow::Error::from))
                .collect::<Result<Vec<_>>>()?,
        );
    }
    // Snapshot membership before invalidation, but only for requests this
    // header can reference. A history pass may have preloaded the entire session.
    let reused = if cache.reuse_node_scans && !matches!(access, ReadAccess::Txn(_)) {
        request_hint
            .into_iter()
            .chain(
                closures
                    .iter()
                    .map(|row| row.segment.request_doc_id.as_str()),
            )
            .map(|id| request_key(scope(id)))
            .filter(|key| {
                cache.requests.contains_key(key)
                    || cache.sources.keys().any(|(request, _)| request == key)
            })
            .collect()
    } else {
        BTreeSet::new()
    };
    for closure in &closures {
        let key = request_key(scope(&closure.segment.request_doc_id));
        if cache
            .requests
            .get(&key)
            .is_some_and(|rows| rows.with_doc_id(&closure.doc_id).next().is_none())
        {
            cache.requests.remove(&key);
        }
        let source_key = (key, closure.segment.source.clone());
        if cache
            .sources
            .get(&source_key)
            .is_some_and(|rows| rows.iter().all(|row| row.doc_id != closure.doc_id))
        {
            cache.sources.remove(&source_key);
        }
    }
    let mut sources = Vec::new();
    let mut seen = RapidHashSet::new();
    for closure in &closures {
        if seen.insert((&closure.segment.request_doc_id, &closure.segment.source)) {
            sources.push((
                closure.segment.request_doc_id.clone(),
                closure.segment.source.clone(),
            ));
        }
    }
    // Do not key these observations by document ID: contradictory observations
    // of one physical ID must reach the shared integrity checker, not become
    // last-writer-wins here. Exact duplicates are harmless to reconstruction.
    let mut records = Vec::new();
    let mut read_sources = Vec::new();
    for (request_doc_id, source) in &sources {
        if cache.source_reads {
            let key = (request_key(scope(request_doc_id)), source.clone());
            if let Some(rows) = cache.sources.get(&key) {
                records.extend(rows.iter().cloned());
            } else {
                let rows =
                    source_rows(access, scope(request_doc_id), source, requester_did).await?;
                records.extend(rows.iter().cloned());
                read_sources.push((key, rows));
            }
            continue;
        }
        let rows = request_rows(
            access,
            scope(request_doc_id),
            requester_did,
            cache,
            &mut local,
        )
        .await?;
        records.extend(rows.for_source(source).cloned());
    }
    // A transaction has a fixed view; a node read may still be receiving
    // additional facts, so reuse its scan only within one opted-in pass.
    if matches!(access, ReadAccess::Txn(_)) || cache.reuse_node_scans {
        cache.requests.extend(local);
        cache.sources.extend(read_sources);
    }
    Ok(ReferencedSegments {
        rows: records,
        reused,
    })
}

/// The records copied into a fork header's own session for its references,
/// at their physical identities.
async fn load_fork_copies(
    access: ReadAccess<'_, '_>,
    header: &gents_protocol::output::rows::TranscriptMessageRow,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<Vec<gents_protocol::output::rows::OutputSegmentRow>> {
    let logicals = header
        .message
        .payload_references()
        .into_iter()
        .map(|reference| {
            format!(
                r#""{}""#,
                gents_store::graphql::escape_graphql_string(&reference.close_doc_id)
            )
        })
        .collect::<BTreeSet<_>>();
    if logicals.is_empty() {
        return Ok(Vec::new());
    }
    let session_id = &header.message.session_id;
    let filter = logicals.into_iter().collect::<Vec<_>>().join(", ");
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let query = format!(
        r#"{{ AgentOutputSegment(filter: {{ {scope}, request_doc_id: {{ _in: [{filter}] }} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"#
    );
    let response = access.query(&query, "load_fork_output_copies").await?;
    Ok(decode_scoped_request_output_segments(
        rows_value(&response, "AgentOutputSegment")?,
        node_did,
        Some(session_id),
        requester_did,
    )?)
}

/// Resolves a fork header from the copies in its own session, refining
/// `SessionFork.resolveIn`. The origin chain is walked only as provenance for
/// replay evidence; content never depends on it. `None` for a fork published
/// before destination-owned copies existed.
async fn reconstruct_fork_copy(
    access: ReadAccess<'_, '_>,
    header: &gents_protocol::output::rows::TranscriptMessageRow,
    node_did: &str,
    requester_did: Option<&str>,
    cache: &mut ReadCache,
) -> Result<Option<ReconstructedScopedMessage>> {
    if !matches!(
        header.message.publication,
        gents_protocol::output::MessagePublication::Fork { .. }
    ) {
        return Ok(None);
    }
    let copies = load_fork_copies(access, header, node_did, requester_did).await?;
    let observed = copies
        .iter()
        .map(|row| ObservedSegment {
            doc_id: &row.doc_id,
            segment: &row.segment,
        })
        .collect::<Vec<_>>();
    let Some(presented) = fork_copy_observations(&header.message, &observed) else {
        return Ok(None);
    };
    let message = reconstruct_message(&presented, &[], &[], &header.message)
        .map_err(anyhow::Error::new)
        .with_context(|| format!("reconstructing fork copy {}", header.doc_id))?;
    let segments = presented
        .iter()
        .map(|record| gents_protocol::output::rows::OutputSegmentRow {
            doc_id: record.doc_id.to_owned(),
            segment: record.segment.clone(),
        })
        .collect();
    let origin = validate_origin_chain(
        access,
        header,
        node_did,
        requester_did,
        cache,
        OriginWalk::Provenance,
    )
    .await?;
    Ok(Some(ReconstructedScopedMessage {
        header: header.clone(),
        origin,
        message,
        segments,
    }))
}

pub(super) async fn reconstruct_scoped_message(
    access: ReadAccess<'_, '_>,
    header_doc_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    cache: &mut ReadCache,
) -> Result<(
    gents_protocol::output::TranscriptMessage,
    gents_protocol::message::Message,
)> {
    let reconstructed = reconstruct_scoped_message_with_facts(
        access,
        header_doc_id,
        node_did,
        requester_did,
        cache,
    )
    .await?;
    Ok((reconstructed.header.message, reconstructed.message))
}

pub(super) async fn reconstruct_scoped_message_with_facts(
    access: ReadAccess<'_, '_>,
    header_doc_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    cache: &mut ReadCache,
) -> Result<ReconstructedScopedMessage> {
    let header = load_header(access, header_doc_id, node_did, requester_did, cache).await?;
    if let Some(copied) =
        reconstruct_fork_copy(access, &header, node_did, requester_did, cache).await?
    {
        return Ok(copied);
    }
    let origin = validate_origin_chain(
        access,
        &header,
        node_did,
        requester_did,
        cache,
        OriginWalk::Required,
    )
    .await?;
    let request_hint = origin.message.request_doc_id.clone();
    let reconstruct = |segments: &[gents_protocol::output::rows::OutputSegmentRow]| {
        let observed = segments
            .iter()
            .map(|row| ObservedSegment {
                doc_id: &row.doc_id,
                segment: &row.segment,
            })
            .collect::<Vec<_>>();
        if origin.doc_id != header.doc_id {
            // Fork equality alone is insufficient: the origin's publication/source
            // constraints must hold too. Fork publication deliberately relaxes those
            // constraints on the child, not on the original authored message.
            reconstruct_message(&observed, &[], &[], &origin.message).map_err(|error| {
                (
                    error,
                    format!("reconstructing fork origin {}", origin.doc_id),
                )
            })?;
        }
        reconstruct_message(&observed, &[], &[], &header.message).map_err(|error| {
            (
                error,
                format!("reconstructing exact canonical message {header_doc_id}"),
            )
        })
    };
    // A node scan reused from an earlier message may predate this message's
    // payload segments; an incomplete result from it is re-read once.
    let ReferencedSegments {
        rows: mut segments,
        reused,
    } = load_referenced_segments(
        access,
        &header,
        request_hint.as_deref(),
        node_did,
        &origin.message.session_id,
        requester_did,
        cache,
    )
    .await?;
    let mut reconstructed = reconstruct(&segments);
    if let Err((error, _)) = &reconstructed {
        let stale = segments
            .iter()
            .map(|row| &row.segment.request_doc_id)
            .chain(request_hint.as_ref())
            .map(|request| (origin.message.session_id.clone(), request.clone()))
            .filter(|request| reused.contains(request))
            .collect::<BTreeSet<_>>();
        if error.is_incomplete() && !stale.is_empty() {
            for request in &stale {
                cache.requests.remove(request);
                cache.sources.retain(|(key, _), _| key != request);
            }
            segments = load_referenced_segments(
                access,
                &header,
                request_hint.as_deref(),
                node_did,
                &origin.message.session_id,
                requester_did,
                cache,
            )
            .await?
            .rows;
            reconstructed = reconstruct(&segments);
        }
    }
    let message =
        reconstructed.map_err(|(error, context)| anyhow::Error::new(error).context(context))?;
    Ok(ReconstructedScopedMessage {
        header,
        origin,
        message,
        segments,
    })
}
