//! Where a background notice stands in provider history. Lean
//! `PromptAssembly.NoticePlacement`.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::ops::Range;

use super::SequencedMessage;

/// What a request had read of its session when it built its input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sight {
    Through(u32),
    ClaimedAt(DateTime<Utc>),
    #[default]
    Unknown,
}

impl Sight {
    fn saw(self, sequence: u32, published_at: DateTime<Utc>) -> bool {
        match self {
            Self::Through(through) => sequence <= through,
            Self::ClaimedAt(claimed_at) => published_at <= claimed_at,
            Self::Unknown => true,
        }
    }
}

/// One canonical message header.
#[derive(Clone, Copy, Debug)]
struct LogRow<'a> {
    pub sequence: u32,
    pub owner: Option<&'a str>,
    /// Marks a completion notice.
    pub published_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Placed {
    /// The row's position in the log.
    pub index: usize,
    /// Compaction cursors that leave this notice in the history: they cover
    /// rows it now follows.
    pub held: Option<Range<u32>>,
}

/// `log` in sequence order, into provider order: a notice stands directly
/// before the first turn that had read it, and one the `current` request has
/// not read is left out. It moves to a turn boundary only, never between a
/// turn's own rows. Lean `NoticePlacement.place`.
fn place_notices<'a>(
    log: &[LogRow<'a>],
    sight: impl Fn(Option<&'a str>) -> Sight,
    current: &'a str,
) -> Vec<Placed> {
    let mut placed = Vec::with_capacity(log.len());
    // A notice no turn has taken, and the first row published after it.
    let mut pending: Vec<(usize, Option<u32>)> = Vec::new();
    // The owner of the last turn row placed.
    let mut turn: Option<Option<&str>> = None;
    let held = |first: Option<u32>, until: u32| {
        first
            .filter(|first| *first < until)
            .map(|first| first..until)
    };
    let saw = |sight: Sight, notice: usize| {
        log[notice]
            .published_at
            .is_some_and(|at| sight.saw(log[notice].sequence, at))
    };
    for (index, row) in log.iter().enumerate() {
        if row.published_at.is_some() {
            pending.push((index, None));
            continue;
        }
        if !pending.is_empty() {
            if row.owner.is_some() && turn == Some(row.owner) {
                for (_, first) in &mut pending {
                    first.get_or_insert(row.sequence);
                }
            } else {
                let owner = sight(row.owner);
                pending.retain_mut(|(notice, first)| {
                    // An earlier turn's row follows it, so this one read it.
                    let read = first.is_some() || saw(owner, *notice);
                    let first = *first.get_or_insert(row.sequence);
                    if read {
                        placed.push(Placed {
                            index: *notice,
                            held: held(Some(first), row.sequence),
                        });
                    }
                    !read
                });
            }
        }
        turn = Some(row.owner);
        placed.push(Placed { index, held: None });
    }
    // A turn under way sends what it started with and what it publishes.
    if turn != Some(Some(current)) {
        let current = sight(Some(current));
        placed.extend(
            pending
                .into_iter()
                .filter(|(notice, first)| first.is_some() || saw(current, *notice))
                .map(|(index, first)| Placed {
                    index,
                    held: held(first, u32::MAX),
                }),
        );
    }
    placed
}

/// The notices no turn's row follows in provider order, which a request that
/// has published nothing is the first to send. Lean `NoticePlacement.firstSent`.
pub fn first_sent<T>(rows: &[T], is_notice: impl Fn(&T) -> bool) -> &[T] {
    let turns = rows
        .iter()
        .rposition(|row| !is_notice(row))
        .map_or(0, |last| last + 1);
    &rows[turns..]
}

/// Lean `NoticePlacement.covered`, negated: whether a compaction cursor leaves
/// a row in the history.
pub fn kept_after(sequence: u32, held: Option<&Range<u32>>, cursor: u32) -> bool {
    sequence > cursor || held.is_some_and(|held| held.contains(&cursor))
}

#[derive(serde::Deserialize)]
struct SightRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    claimed_at: Option<String>,
    background_completion_input_through_sequence: Option<u32>,
}

impl SightRow {
    fn sight(&self) -> Result<Sight> {
        if let Some(through) = self.background_completion_input_through_sequence {
            return Ok(Sight::Through(through));
        }
        self.claimed_at.as_deref().map_or(Ok(Sight::Unknown), |at| {
            Ok(Sight::ClaimedAt(parse_time(at)?))
        })
    }
}

fn parse_time(value: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(value)
        .with_context(|| format!("invalid publication or claim time {value:?}"))?
        .with_timezone(&Utc))
}

type Sights = rapidhash::RapidHashMap<String, Sight>;

/// Adds the sights of `owners` not already in `sights`.
#[cfg(feature = "embedded-node")]
async fn load_sights(
    access: &gents_store::config_client::ConfigAccess,
    owners: impl Iterator<Item = &str>,
    sights: &mut Sights,
) -> Result<()> {
    use gents_protocol::document_query::{fields::agent_request as fields, Filter, Query};
    let missing = owners
        .filter(|owner| !sights.contains_key(*owner))
        .collect::<std::collections::BTreeSet<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    let missing = missing.into_iter().collect::<Vec<_>>();
    for batch in missing.chunks(256) {
        let query = Query::select(
            gents_protocol::document_query::Selection::doc_id()
                .field(fields::CLAIMED_AT)
                .field(fields::BACKGROUND_COMPLETION_INPUT_THROUGH_SEQUENCE),
        )
        .filter(Filter::any_of(fields::DOC_ID, batch.iter().copied()))
        .render();
        let response = access
            .execute_with_variables(&query.document, &query.variables)
            .await?;
        let rows: Vec<SightRow> = serde_json::from_value(response["data"]["AgentRequest"].clone())
            .context("request sight query omitted AgentRequest rows")?;
        for row in rows {
            let sight = row.sight()?;
            sights.insert(row.doc_id, sight);
        }
    }
    Ok(())
}

/// Reorders `rows`, in sequence order, as `place_notices` places them.
#[cfg(feature = "embedded-node")]
pub(super) async fn place_history(
    access: &gents_store::config_client::ConfigAccess,
    current_request_doc_id: &str,
    rows: Vec<SequencedMessage>,
) -> Result<Vec<SequencedMessage>> {
    if rows.iter().all(|row| row.completion_notice.is_none()) {
        return Ok(rows);
    }
    let published = rows
        .iter()
        .map(|row| {
            row.completion_notice
                .as_ref()
                .map(|notice| parse_time(&notice.published_at))
                .transpose()
        })
        .collect::<Result<Vec<_>>>()?;
    let mut sights = Sights::default();
    load_sights(
        access,
        rows.iter()
            .filter_map(|row| row.request_doc_id.as_deref())
            .chain([current_request_doc_id]),
        &mut sights,
    )
    .await?;
    let sight = |owner: Option<&str>| {
        owner
            .and_then(|owner| sights.get(owner).copied())
            .unwrap_or_default()
    };
    let log = rows
        .iter()
        .zip(published)
        .map(|(row, published_at)| LogRow {
            sequence: row.sequence,
            owner: row.request_doc_id.as_deref(),
            published_at,
        })
        .collect::<Vec<_>>();
    let placed = place_notices(&log, sight, current_request_doc_id);
    drop(log);
    let mut rows = rows.into_iter().map(Some).collect::<Vec<_>>();
    Ok(placed
        .into_iter()
        .filter_map(|placed| {
            let mut row = rows[placed.index].take()?;
            row.held = placed.held;
            Some(row)
        })
        .collect())
}

/// Lean `NoticePlacement.loadFloor`, over headers read newest first from a
/// compaction cursor.
#[derive(Default)]
struct LoadFloor {
    /// The owner of the last turn through the cursor, and its newest row.
    turn: Option<(Option<String>, u32)>,
    /// A notice has a turn's row behind it, so the cursor may hold it.
    open: bool,
}

impl LoadFloor {
    /// The floor, once a row of an earlier turn settles it: every notice
    /// before that row stands before the last turn.
    fn visit(&mut self, sequence: u32, owner: Option<&str>, notice: bool) -> Option<u32> {
        if notice {
            self.open |= self.turn.is_some();
            return None;
        }
        match &self.turn {
            None => {
                self.turn = Some((owner.map(str::to_owned), sequence));
                None
            }
            Some((turn, _)) if turn.is_some() && turn.as_deref() == owner => None,
            Some(_) => Some(self.floor(sequence)),
        }
    }

    fn floor(&self, before: u32) -> u32 {
        if self.open {
            before
        } else {
            self.turn.as_ref().map_or(0, |(_, newest)| *newest)
        }
    }

    /// The floor once the session's first row has been visited.
    fn exhausted(&self) -> u32 {
        self.floor(0)
    }
}

/// The oldest sequence a history load past `cursor` reads: enough to find every
/// notice the cursor holds and the turn the later rows belong to.
#[cfg(feature = "embedded-node")]
pub(super) async fn load_floor(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    cursor: u32,
) -> Result<u32> {
    use gents_protocol::output::rows::{decode_transcript_message_row, AGENT_MESSAGE_FIELDS};
    use gents_protocol::output::MessagePublication;

    // The last turn usually fits the first page.
    const FIRST_PAGE: u64 = 32;
    const PAGE: u64 = 256;
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let scope = scope.as_str();
    access
        .transact_readonly("session.history_load_floor", |txn| {
            Box::pin(async move {
                let mut floor = LoadFloor::default();
                let (mut upper, mut limit) = (cursor, FIRST_PAGE);
                loop {
                    let response = txn
                        .execute(&format!(
                            "{{ AgentMessage(filter: {{ {scope}, sequence: {{ _le: {upper} }} }}, order: {{ sequence: DESC }}, limit: {limit}) {{ {AGENT_MESSAGE_FIELDS} }} }}"
                        ))
                        .await?;
                    let page = response["data"]["AgentMessage"]
                        .as_array()
                        .context("load floor query omitted AgentMessage rows")?
                        .iter()
                        .map(|row| decode_transcript_message_row(row).map_err(anyhow::Error::from))
                        .collect::<Result<Vec<_>>>()?;
                    // A fork's header names its row; the origin says what it is.
                    let forks = page
                        .iter()
                        .filter(|row| {
                            matches!(row.message.publication, MessagePublication::Fork { .. })
                        })
                        .map(|row| row.doc_id.as_str())
                        .collect::<Vec<_>>();
                    let origins = super::output::visible_fork_origins(
                        txn,
                        node_did,
                        requester_did,
                        &forks,
                    )
                    .await?;
                    for row in &page {
                        let header = origins.get(&row.doc_id).unwrap_or(&row.message);
                        if let Some(found) = floor.visit(
                            row.message.sequence,
                            header.request_doc_id.as_deref(),
                            header.completion_notice().is_some(),
                        ) {
                            return Ok(found);
                        }
                    }
                    match page.last() {
                        Some(last) if page.len() as u64 == limit && last.message.sequence > 0 => {
                            upper = last.message.sequence - 1;
                            limit = PAGE;
                        }
                        _ => return Ok(floor.exhausted()),
                    }
                }
            })
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::contracts_notice_placement as model;
    use gents_protocol::message::Message;

    #[test]
    fn notices_stand_where_the_lean_model_places_them() {
        let time = |at: u64| DateTime::from_timestamp(i64::try_from(at).unwrap(), 0).unwrap();
        model::replay(|case| {
            let owners = (0..case.sights.len())
                .map(|owner| owner.to_string())
                .collect::<Vec<_>>();
            let sight = |owner: Option<&str>| {
                let sight = &case.sights[owner.unwrap().parse::<usize>().unwrap()];
                match (sight.through, sight.claimed_at) {
                    (Some(through), None) => Sight::Through(u32::try_from(through).unwrap()),
                    (None, Some(at)) => Sight::ClaimedAt(time(at)),
                    (None, None) => Sight::Unknown,
                    both => panic!("unmodeled sight {both:?}"),
                }
            };
            let log = case
                .rows
                .iter()
                .map(|row| LogRow {
                    sequence: u32::try_from(row.sequence).unwrap(),
                    owner: Some(&owners[usize::try_from(row.owner).unwrap()]),
                    published_at: row.published.map(time),
                })
                .collect::<Vec<_>>();
            let current = &owners[usize::try_from(case.current).unwrap()];
            let placed = place_notices(&log, sight, current);
            let sequence = |at: usize| u64::from(log[at].sequence);
            let profile = gents_loop::provider_input::ProviderInputProfile::ClaudeMessages;
            let rows = placed
                .iter()
                .map(|row| {
                    let sequence = log[row.index].sequence;
                    (sequence, Message::user(sequence.to_string()))
                })
                .collect::<Vec<_>>();
            let kept = |at: usize, cursor: u32| {
                let row: &Placed = &placed[at];
                kept_after(log[row.index].sequence, row.held.as_ref(), cursor)
            };
            let notice = |at: usize| log[placed[at].index].published_at.is_some();
            let unsplittable =
                gents_loop::compaction::splits_without_cursor(profile, &rows, notice, kept);
            let floor = |cursor: u32| {
                let mut floor = LoadFloor::default();
                log.iter()
                    .rev()
                    .filter(|row| row.sequence <= cursor)
                    .find_map(|row| {
                        floor.visit(row.sequence, row.owner, row.published_at.is_some())
                    })
                    .unwrap_or_else(|| floor.exhausted())
            };
            model::NoticePlacementOutput {
                splits: (1..=rows.len())
                    .map(|split| {
                        (!unsplittable.contains(&split))
                            .then(|| {
                                gents_loop::compaction::compacted_through_sequence(
                                    profile, &rows, split,
                                )
                            })
                            .flatten()
                            .map(u64::from)
                    })
                    .collect(),
                floors: log
                    .iter()
                    .map(|row| u64::from(floor(row.sequence)))
                    .collect(),
                first_sent: first_sent(&placed, |row| log[row.index].published_at.is_some())
                    .iter()
                    .map(|row| sequence(row.index))
                    .collect(),
                order: placed
                    .iter()
                    .map(|row| case.rows[row.index].sequence)
                    .collect(),
                loaded: log
                    .iter()
                    .map(|cursor| {
                        placed
                            .iter()
                            .filter(|row| {
                                kept_after(
                                    log[row.index].sequence,
                                    row.held.as_ref(),
                                    cursor.sequence,
                                )
                            })
                            .map(|row| case.rows[row.index].sequence)
                            .collect()
                    })
                    .collect(),
            }
        });
    }
}
