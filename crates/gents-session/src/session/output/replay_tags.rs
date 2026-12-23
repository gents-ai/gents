use anyhow::Result;
use gents_loop::claude_messages_body::{ReplayTag, ResolvedReplayEvidence};
use gents_protocol::output::OutputSource;

use super::access::ReadAccess;
use super::replay_candidates::load_canonical_assistant_candidates_using;
use super::{replay_violation, CanonicalProviderCoordinate, CanonicalReplayScope};

/// Per resolution only. Each requested coordinate keeps every matching
/// physical row in candidate order, including ambiguous matches.
pub(super) type Selection<'a> =
    rapidhash::RapidHashMap<(&'a str, CanonicalProviderCoordinate), Vec<usize>>;

fn key(tag: &ReplayTag) -> Result<(&str, CanonicalProviderCoordinate)> {
    let OutputSource::ProviderTurn {
        scope,
        turn_index,
        attempt,
    } = tag.source
    else {
        return Err(replay_violation(
            "canonical replay tag is not a provider source",
        ));
    };
    Ok((
        &tag.request_doc_id,
        CanonicalProviderCoordinate {
            scope,
            turn_index,
            attempt,
        },
    ))
}

pub(super) fn selection(tags: &[ReplayTag]) -> Result<Selection<'_>> {
    tags.iter().map(|tag| Ok((key(tag)?, Vec::new()))).collect()
}

/// Resolve all requested tags from one physically bounded canonical candidate
/// view. Preserve input order and every physical match (including zero or
/// multiple matches) for the replay owner to reject, without a cross-boundary
/// cache or a coordinate-to-single-winner map.
pub async fn resolve_canonical_replay_tags_on(
    access: &gents_store::config_client::ConfigAccess,
    scope: CanonicalReplayScope<'_>,
    boundary: &gents_protocol::transcript::SourceBoundary,
    tags: &[ReplayTag],
) -> Result<Vec<(ReplayTag, Vec<ResolvedReplayEvidence>)>> {
    resolve_canonical_replay_tags_using(ReadAccess::Config(access), access, scope, boundary, tags)
        .await
}

#[cfg(test)]
pub(crate) async fn resolve_canonical_replay_tags(
    access: &gents_store::config_client::ConfigAccess,
    scope: CanonicalReplayScope<'_>,
    boundary: &gents_protocol::transcript::SourceBoundary,
    tags: &[ReplayTag],
) -> Result<Vec<(ReplayTag, Vec<ResolvedReplayEvidence>)>> {
    resolve_canonical_replay_tags_on(access, scope, boundary, tags).await
}

async fn resolve_canonical_replay_tags_using(
    access: ReadAccess<'_, '_>,
    requests: &impl super::replay_request::ReplayRequestReader,
    scope: CanonicalReplayScope<'_>,
    boundary: &gents_protocol::transcript::SourceBoundary,
    tags: &[ReplayTag],
) -> Result<Vec<(ReplayTag, Vec<ResolvedReplayEvidence>)>> {
    let mut selected = selection(tags)?;
    let candidates = load_canonical_assistant_candidates_using(
        access,
        requests,
        scope,
        boundary,
        Some(&selected),
    )
    .await?;
    for (index, candidate) in candidates.iter().enumerate() {
        if candidate.capture.is_some() {
            let key = (candidate.request_doc_id.as_str(), candidate.coordinate);
            selected
                .get_mut(&key)
                .expect("candidate selected by coordinate")
                .push(index);
        }
    }
    tags.iter()
        .map(|tag| {
            let evidence = selected[&key(tag)?]
                .iter()
                .map(|&index| &candidates[index])
                .map(|candidate| {
                    let gents_protocol::message::Message::Assistant { content, .. } =
                        &candidate.message
                    else {
                        return Err(replay_violation(
                            "canonical replay candidate is not an assistant message",
                        ));
                    };
                    replay_ensure!(
                        content.len() == candidate.block_indices.len(),
                        "canonical replay block positions do not match the message"
                    );
                    let capture = candidate.capture.as_ref().expect("capture filtered above");
                    // An undecodable capture leaves the turn without evidence
                    // of its producing prefix, which makes it non-replayable.
                    let captured = gents_loop::provider_input::replay_frontier::flatten(
                        &capture.body,
                        capture.wire,
                    )
                    .ok();
                    Ok(ResolvedReplayEvidence {
                        origin: if candidate.complete {
                            gents_loop::claude_messages_body::ReplayOrigin::AcceptedProvider
                        } else {
                            gents_loop::claude_messages_body::ReplayOrigin::RecoveredProvider
                        },
                        reasoning: content
                            .iter()
                            .zip(&candidate.block_indices)
                            .filter_map(|(block, index)| match block {
                                gents_protocol::message::AssistantContent::Reasoning(reasoning) => {
                                    Some((*index, reasoning.content.clone()))
                                }
                                _ => None,
                            })
                            .collect(),
                        issuer: capture.issuer.clone(),
                        wire: capture.wire,
                        physical_header: candidate.header_doc_id.clone(),
                        complete: candidate.complete,
                        captured,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((tag.clone(), evidence))
        })
        .collect()
}

#[cfg(test)]
pub(crate) async fn resolve_canonical_replay_tag(
    access: &gents_store::config_client::ConfigAccess,
    scope: CanonicalReplayScope<'_>,
    boundary: &gents_protocol::transcript::SourceBoundary,
    tag: &ReplayTag,
) -> Result<Vec<ResolvedReplayEvidence>> {
    Ok(
        resolve_canonical_replay_tags(access, scope, boundary, std::slice::from_ref(tag))
            .await?
            .pop()
            .expect("singleton replay resolution returns one entry")
            .1,
    )
}
