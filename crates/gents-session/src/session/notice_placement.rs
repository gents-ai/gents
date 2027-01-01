//! Where a background notice stands in provider history. Lean
//! `PromptAssembly.NoticePlacement`.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::ops::Range;

use super::SequencedMessage;

/// What a request had read of its session when it built its input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sight {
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
pub struct LogRow<'a> {
    pub sequence: u32,
    pub owner: Option<&'a str>,
    /// Marks a completion notice.
    pub published_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    /// The row's position in the log.
    pub index: usize,
    /// Compaction cursors that leave this notice in the history: they cover
    /// rows it now follows.
    pub held: Option<Range<u32>>,
}

/// `log` in sequence order, into provider order: a notice stands directly
/// before the first row of a request that had read it, and one the `current`
/// request has not read is left out.
pub fn place_notices<'a>(
    log: &[LogRow<'a>],
    sight: impl Fn(Option<&'a str>) -> Sight,
    current: Sight,
) -> Vec<Placed> {
    let mut placed = Vec::with_capacity(log.len());
    // A notice no row has read, and the first row published after it.
    let mut pending: Vec<(usize, Option<u32>)> = Vec::new();
    let held = |first: Option<u32>, until: u32| {
        first
            .filter(|first| *first < until)
            .map(|first| first..until)
    };
    for (index, row) in log.iter().enumerate() {
        if row.published_at.is_some() {
            pending.push((index, None));
            continue;
        }
        if !pending.is_empty() {
            let owner = sight(row.owner);
            pending.retain_mut(|(notice, first)| {
                first.get_or_insert(row.sequence);
                let read = log[*notice]
                    .published_at
                    .is_some_and(|at| owner.saw(log[*notice].sequence, at));
                if read {
                    placed.push(Placed {
                        index: *notice,
                        held: held(*first, row.sequence),
                    });
                }
                !read
            });
        }
        placed.push(Placed { index, held: None });
    }
    placed.extend(
        pending
            .into_iter()
            .filter(|(notice, _)| {
                log[*notice]
                    .published_at
                    .is_some_and(|at| current.saw(log[*notice].sequence, at))
            })
            .map(|(index, first)| Placed {
                index,
                held: held(first, u32::MAX),
            }),
    );
    placed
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
    let placed = place_notices(&log, sight, sight(Some(current_request_doc_id)));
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

#[derive(serde::Deserialize)]
struct FloorRow {
    sequence: u32,
    message_key: String,
    request_doc_id: Option<String>,
    created_at: String,
}

/// The oldest sequence at or below `cursor` a history load must read to find
/// every notice the cursor holds: no row through the cursor had read it.
#[cfg(feature = "embedded-node")]
pub(super) async fn held_floor(
    access: &gents_store::config_client::ConfigAccess,
    session_scope: &str,
    cursor: u32,
) -> Result<Option<u32>> {
    use gents_protocol::background_completion::{
        is_background_completion_notification_message_key as is_notice,
        BACKGROUND_COMPLETION_NOTIFICATION_KEY_GE as GE,
        BACKGROUND_COMPLETION_NOTIFICATION_KEY_LT as LT,
    };
    const PAGE: usize = 256;
    let read = |upper: u32, notices: String, limit: usize| async move {
        let response = access
            .execute(&format!(
                "{{ AgentMessage(filter: {{ {session_scope}, sequence: {{ _le: {upper} }}{notices} }}, order: {{ sequence: DESC }}, limit: {limit}) {{ sequence message_key request_doc_id created_at }} }}"
            ))
            .await?;
        serde_json::from_value::<Vec<FloorRow>>(response["data"]["AgentMessage"].clone())
            .context("held notice query omitted AgentMessage rows")
    };
    let newest = read(
        cursor,
        format!(", message_key: {{ _ge: \"{GE}\", _lt: \"{LT}\" }}"),
        1,
    )
    .await?;
    if newest.is_empty() {
        return Ok(None);
    }
    let mut sights = Sights::default();
    let (mut through, mut claimed_at) = (None::<u32>, None::<DateTime<Utc>>);
    let mut floor = None;
    let mut upper = cursor;
    loop {
        let page = read(upper, String::new(), PAGE).await?;
        load_sights(
            access,
            page.iter()
                .filter(|row| !is_notice(&row.message_key))
                .filter_map(|row| row.request_doc_id.as_deref()),
            &mut sights,
        )
        .await?;
        for row in &page {
            if is_notice(&row.message_key) {
                let published_at = parse_time(&row.created_at)?;
                if through.is_some_and(|through| row.sequence <= through)
                    || claimed_at.is_some_and(|claimed_at| published_at <= claimed_at)
                {
                    return Ok(floor);
                }
                floor = Some(row.sequence);
                continue;
            }
            match row
                .request_doc_id
                .as_deref()
                .and_then(|owner| sights.get(owner))
            {
                Some(Sight::Through(sequence)) => through = through.max(Some(*sequence)),
                Some(Sight::ClaimedAt(at)) => claimed_at = claimed_at.max(Some(*at)),
                Some(Sight::Unknown) | None => {}
            }
        }
        match page.last() {
            Some(last) if page.len() == PAGE && last.sequence > 0 => upper = last.sequence - 1,
            _ => return Ok(floor),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::contracts_notice_placement as model;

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
            let current = sight(Some(&owners[usize::try_from(case.current).unwrap()]));
            let placed = place_notices(&log, sight, current);
            model::NoticePlacementOutput {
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
