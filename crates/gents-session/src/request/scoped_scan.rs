use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};

use gents_protocol::row::AgentRequestRow;

pub(crate) struct ActorScan<T, F> {
    pub(crate) actor: String,
    pub(crate) outcome: Result<T, F>,
}

#[derive(Debug)]
pub(crate) enum ScopedScanCause<F> {
    MissingScan,
    Failed(F),
}

#[derive(Debug)]
pub(crate) struct ScopedScanFailure<F> {
    pub(crate) actor: String,
    pub(crate) cause: ScopedScanCause<F>,
}

pub(crate) struct ScopedScans<T, F> {
    pub(crate) scanned: Vec<(String, T)>,
    pub(crate) failures: Vec<ScopedScanFailure<F>>,
}

#[derive(Debug)]
pub(crate) struct ScopedScanBatch<F> {
    pub(crate) rows: Vec<AgentRequestRow>,
    pub(crate) failures: Vec<ScopedScanFailure<F>>,
}

pub(crate) fn needs_rescan<F>(failures: &[F]) -> bool {
    !failures.is_empty()
}

pub(crate) fn collect_scoped_scans<'a, A, T, F>(
    actors: A,
    scans: Vec<ActorScan<T, F>>,
) -> ScopedScans<T, F>
where
    A: IntoIterator<Item = &'a str>,
{
    let mut outcomes = RapidHashMap::with_capacity(scans.len());
    for scan in scans {
        outcomes.entry(scan.actor).or_insert(scan.outcome);
    }
    let mut merged = RapidHashSet::new();
    let mut scanned = Vec::new();
    let mut failures = Vec::new();
    for actor in actors {
        if !merged.insert(actor) {
            continue;
        }
        let cause = match outcomes.remove(actor) {
            None => ScopedScanCause::MissingScan,
            Some(Err(error)) => ScopedScanCause::Failed(error),
            Some(Ok(scan)) => {
                scanned.push((actor.to_owned(), scan));
                continue;
            }
        };
        failures.push(ScopedScanFailure {
            actor: actor.to_owned(),
            cause,
        });
    }
    ScopedScans { scanned, failures }
}

pub(crate) fn merge_scoped_scans<'a, A, F>(
    actors: A,
    scans: Vec<ActorScan<Vec<AgentRequestRow>, F>>,
    positions: &RapidHashMap<String, u64>,
) -> ScopedScanBatch<F>
where
    A: IntoIterator<Item = &'a str>,
{
    let ScopedScans { scanned, failures } = collect_scoped_scans(actors, scans);
    let mut seen = RapidHashSet::new();
    let mut rows = Vec::new();
    for (actor, observed) in scanned {
        rows.extend(observed.into_iter().filter(|row| {
            row.agent_did.as_deref() == Some(actor.as_str())
                && row
                    .doc_id
                    .as_ref()
                    .is_some_and(|doc| seen.insert(doc.clone()))
        }));
    }
    rows.sort_by(|a, b| {
        (a.created_at.as_deref(), &a.request_id).cmp(&(b.created_at.as_deref(), &b.request_id))
    });
    rows.sort_by_key(|row| {
        row.doc_id
            .as_ref()
            .and_then(|id| positions.get(id).copied())
    });
    ScopedScanBatch { rows, failures }
}

#[cfg(test)]
mod tests {
    use rapidhash::{HashMapExt, RapidHashMap};

    use gents_lean_vocab::families::watcher_scoped_scan_batch::{
        BatchOutput, ScopedFailure, ScopedRow,
    };
    use gents_protocol::row::AgentRequestRow;

    use super::{merge_scoped_scans, needs_rescan, ActorScan, ScopedScanCause};

    #[test]
    fn scoped_scan_merge_follows_the_lean_model() {
        gents_lean_vocab::families::watcher_scoped_scan_batch::replay::<String>(|input| {
            let legacy_rank = |doc: &str| {
                input
                    .legacy_order
                    .iter()
                    .position(|id| id == doc)
                    .unwrap_or(input.legacy_order.len())
            };
            let scans = input
                .scans
                .iter()
                .map(|scan| ActorScan {
                    actor: scan.actor.clone(),
                    outcome: match scan.status.as_str() {
                        "ok" => Ok(scan
                            .rows
                            .iter()
                            .map(|row| AgentRequestRow {
                                doc_id: Some(row.doc_id.clone()),
                                agent_did: Some(row.selected_agent.clone()),
                                created_at: Some(format!("{:020}", legacy_rank(&row.doc_id))),
                                ..AgentRequestRow::default()
                            })
                            .collect()),
                        status => Err(status.to_owned()),
                    },
                })
                .collect();
            let mut positions = RapidHashMap::new();
            for (position, doc) in input.arrival_order.iter().enumerate() {
                positions.entry(doc.clone()).or_insert(position as u64);
            }
            let batch = merge_scoped_scans(
                input.active_agents.iter().map(String::as_str),
                scans,
                &positions,
            );
            let rescan = needs_rescan(&batch.failures);
            BatchOutput {
                rows: batch
                    .rows
                    .into_iter()
                    .map(|row| ScopedRow {
                        doc_id: row.doc_id.unwrap_or_default(),
                        selected_agent: row.agent_did.unwrap_or_default(),
                    })
                    .collect(),
                failures: batch
                    .failures
                    .into_iter()
                    .map(|failure| ScopedFailure {
                        actor: failure.actor,
                        reason: match failure.cause {
                            ScopedScanCause::MissingScan => "missing_scan".to_owned(),
                            ScopedScanCause::Failed(status) => status,
                        },
                    })
                    .collect(),
                needs_rescan: rescan,
            }
        });
    }
}
