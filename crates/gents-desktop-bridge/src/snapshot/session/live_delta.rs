use super::*;
use gents_observe::client_projection::canonical_output::canonical_live_text;

fn live_text_hash(value: &str) -> String {
    // FNV-1a: projection-continuity checksum only, not a security primitive.
    let mut hash = 0x811c9dc5_u32;
    for byte in value.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x01000193);
    }
    format!("{hash:08x}")
}

fn live_text_patch(
    value: Option<&str>,
    base_byte_len: usize,
    base_hash: &str,
) -> SessionLiveTextPatchView {
    let value = normalize_optional(value).unwrap_or_default();
    let byte_len = value.len();
    let hash = live_text_hash(&value);
    let prefix_matches = base_byte_len <= byte_len
        && value.is_char_boundary(base_byte_len)
        && live_text_hash(&value[..base_byte_len]) == base_hash;
    let (mode, patch_value) = if prefix_matches && base_byte_len == byte_len {
        ("unchanged", String::new())
    } else if prefix_matches {
        ("append", value[base_byte_len..].to_string())
    } else {
        ("replace", value)
    };
    SessionLiveTextPatchView {
        mode: mode.to_string(),
        value: patch_value,
        byte_len,
        hash,
    }
}

/// A base cursor must equal the live cursor exactly: it names the source the
/// follower's text came from. An empty base is not a cursor at all and is
/// decided by [`starts_from_empty`].
fn accepts_live_cursor(base: Option<&str>, current: Option<&str>, terminal: bool) -> bool {
    !terminal && base.is_some() && base == current
}

/// An empty base names no prior live source, so a follower that has never read
/// the request adopts the first cursor it is shown (Lean
/// `ClientLiveDelta.startsFromEmpty`). A finished request still needs the
/// bounded read; with no live text there is nothing to adopt.
fn starts_from_empty(empty: bool, current: Option<&str>, terminal: bool) -> bool {
    !terminal && empty && current.is_some()
}

/// Whether `base` names no prior live text: no cursor and zero-length content
/// and reasoning. Such a base is answered from the live text when there is
/// any, and with `unchanged` until the request goes live.
fn is_empty_live_base(base: &LiveDeltaBase<'_>) -> bool {
    base.cursor.is_empty()
        && base.content_byte_len == 0
        && base.content_hash == live_text_hash("")
        && base.reasoning_byte_len == 0
        && base.reasoning_hash == live_text_hash("")
}

pub struct LiveDeltaBase<'a> {
    pub cursor: &'a str,
    pub content_byte_len: usize,
    pub content_hash: &'a str,
    pub reasoning_byte_len: usize,
    pub reasoning_hash: &'a str,
}

pub struct LiveDeltaStores<'a> {
    pub request: &'a ClientStore,
    pub store: &'a ClientStore,
    pub revision: gents_observe::client_projection::observe::StoreProjectionRevision,
}

pub async fn build_session_live_delta(
    core: &ClientRuntime,
    session_id: &str,
    node_did: Option<&str>,
    request_id: &str,
    base: LiveDeltaBase<'_>,
) -> anyhow::Result<SessionLiveDeltaView> {
    let started = std::time::Instant::now();
    let (observed, revision) = core
        .stores()
        .snapshot_with_revision(node_did.unwrap_or_default());
    let mut live_store = ClientStore::default();
    if let Some(node_did) = node_did {
        if let Some(reason) = core.session_unreadable_reason(node_did) {
            anyhow::bail!(reason);
        }
        let access = core
            .operator_observation_graphql(node_did)
            .map(ConfigAccess::Graphql)
            .ok_or_else(|| anyhow::anyhow!("Connect to the runtime to read this session."))?;
        live_store = gents_observe::client_projection::query::load_session_request_live_store_on(
            &access, &observed, session_id, node_did, request_id,
        )
        .await?;
    }
    let empty_base = is_empty_live_base(&base);
    let mut delta = build_session_live_delta_from_store(
        LiveDeltaStores {
            request: &observed,
            store: &live_store,
            revision,
        },
        session_id,
        node_did,
        request_id,
        base,
    );
    if delta.outcome != "snapshotRequired" {
        if let Some(node) = node_did {
            let matching = observed
                .requests
                .iter()
                .filter(|request| {
                    request.request_id == request_id
                        && request.node_did.as_deref() == Some(node)
                        && request.session_id.as_deref() == Some(session_id)
                })
                .collect::<Vec<_>>();
            if let [request] = matching.as_slice() {
                let generation = super::inference_activity::active_generation(
                    request, node, session_id, request_id,
                );
                if let Some(generation) = generation {
                    let inference = super::inference_activity::read_activity(
                        core, request, node, session_id, request_id,
                    )
                    .await?;
                    delta.inference_activity = inference.activity;
                    delta.inference_refused_model = inference.refused_model;
                    let latest = core.stores().snapshot(node);
                    let current = latest
                        .requests
                        .iter()
                        .filter(|row| {
                            row.request_id == request_id
                                && row.node_did.as_deref() == Some(node)
                                && row.session_id.as_deref() == Some(session_id)
                        })
                        .collect::<Vec<_>>();
                    if !matches!(current.as_slice(), [row] if row.doc_id == request.doc_id && row.requester_did == request.requester_did && super::inference_activity::active_generation(row, node, session_id, request_id) == Some(generation))
                    {
                        delta.outcome = "snapshotRequired".into();
                        delta.inference_activity = None;
                        delta.inference_refused_model = None;
                    }
                } else {
                    delta.outcome = "snapshotRequired".into();
                }
            } else if !empty_base || !matching.is_empty() {
                delta.outcome = "snapshotRequired".into();
            }
        } else {
            delta.outcome = "snapshotRequired".into();
        }
    }
    tracing::debug!(
        target: "gents_desktop::chat", session_id, request_id,
        outcome = %delta.outcome,
        output_segments = live_store.output_segments.len(),
        message_headers = live_store.transcript_messages.len(),
        elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0,
        "projected scoped live session output"
    );
    Ok(delta)
}

/// The cursor is bound to `request_store`'s request row, so a lagging replica
/// yields the same cursor on both paths.
pub(crate) fn build_session_live_delta_from_store(
    stores: LiveDeltaStores<'_>,
    session_id: &str,
    node_did: Option<&str>,
    request_id: &str,
    base: LiveDeltaBase<'_>,
) -> SessionLiveDeltaView {
    let LiveDeltaStores {
        request: request_store,
        store,
        revision,
    } = stores;
    let revision = SessionProjectionRevisionView {
        store_version: revision.store_version,
        provenance_version: revision.provenance_version,
    };
    let empty_base = is_empty_live_base(&base);
    // A follower that does not know the session yet has no request row in its
    // own store; the live read it just took carries that row, so both the turn
    // state and the live target are selected from it. Every other base reads
    // the client's store, which keeps the cursor bound to the row the snapshot
    // saw.
    let known = request_store.requests.iter().any(|request| {
        request.request_id == request_id && request.session_id.as_deref() == Some(session_id)
    });
    let unknown_session = empty_base && !known;
    let live_request = if unknown_session {
        store
    } else {
        request_store
    };
    let derive_turn = |source: &ClientStore| {
        node_did.map_or_else(
            || source.derive_turn_for_request(request_id),
            |node| source.derive_turn_for_request_for_node(request_id, node),
        )
    };
    let turn_state = derive_turn(store).or_else(|| derive_turn(live_request));
    let mut result = SessionLiveDeltaView {
        outcome: "snapshotRequired".into(),
        revision,
        request_id: request_id.into(),
        turn_state: turn_state.map(turn_state_label).map(str::to_owned),
        inference_activity: None,
        inference_refused_model: None,
        status: None,
        content: None,
        reasoning: None,
        live_cursor: None,
    };
    if !is_live_turn_state(turn_state) {
        // A follower with no base and no turn to continue is told the request
        // is unchanged: a snapshot has nothing to add. A finished turn keeps
        // the snapshot path.
        if empty_base && turn_state.is_none() {
            result.outcome = "unchanged".into();
        }
        return result;
    }
    let Some(live) = canonical_live_text(live_request, store, session_id, node_did, request_id)
    else {
        if empty_base {
            result.outcome = "unchanged".into();
        }
        return result;
    };
    let accepted = if empty_base {
        starts_from_empty(true, Some(&live.cursor), false)
    } else {
        accepts_live_cursor(Some(base.cursor), Some(&live.cursor), false)
    };
    if !accepted {
        return result;
    }
    let content = live_text_patch(
        Some(&live.content),
        base.content_byte_len,
        base.content_hash,
    );
    let reasoning = live_text_patch(
        Some(&live.reasoning),
        base.reasoning_byte_len,
        base.reasoning_hash,
    );
    result.outcome = if content.mode == "unchanged" && reasoning.mode == "unchanged" {
        "unchanged"
    } else {
        "delta"
    }
    .into();
    result.content = Some(content);
    result.reasoning = Some(reasoning);
    result.live_cursor = Some(live.cursor);
    result
}

#[cfg(test)]
#[path = "live_delta/tests.rs"]
mod tests;
