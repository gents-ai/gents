//! Which finished sessions may be deleted. Lean `Proofs.Session.Retention`.

use gents_protocol::operations::session::KeepReason;
use rapidhash::{HashMapExt, RapidHashMap};

/// What was observed about one session. `None` means unknown, for `limit` it means off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    pub limit: Option<u64>,
    pub live_request: Option<bool>,
    pub open_work: Option<bool>,
    pub active_goal: Option<bool>,
    pub named_by: Option<bool>,
    pub kept_parent: Option<bool>,
    pub last_activity: Option<u64>,
    pub now: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub delete: bool,
    pub reason: Option<KeepReason>,
}

fn keep(reason: KeepReason) -> Decision {
    Decision {
        delete: false,
        reason: Some(reason),
    }
}

const ERASE: Decision = Decision {
    delete: true,
    reason: None,
};

/// Deletion is permanent, so anything unknown keeps the session.
#[must_use]
pub fn retention_decision(facts: &Facts) -> Decision {
    let Some(limit) = facts.limit else {
        return keep(KeepReason::NoLimit);
    };
    let Some(live_request) = facts.live_request else {
        return keep(KeepReason::Unknown);
    };
    if live_request {
        return keep(KeepReason::LiveRequest);
    }
    let Some(open_work) = facts.open_work else {
        return keep(KeepReason::Unknown);
    };
    if open_work {
        return keep(KeepReason::OpenWork);
    }
    let Some(active_goal) = facts.active_goal else {
        return keep(KeepReason::Unknown);
    };
    if active_goal {
        return keep(KeepReason::ActiveGoal);
    }
    let Some(named_by) = facts.named_by else {
        return keep(KeepReason::Unknown);
    };
    if named_by {
        return keep(KeepReason::NamedBy);
    }
    let Some(kept_parent) = facts.kept_parent else {
        return keep(KeepReason::Unknown);
    };
    if kept_parent {
        return keep(KeepReason::KeptParent);
    }
    let Some(last_activity) = facts.last_activity else {
        return keep(KeepReason::Unknown);
    };
    if last_activity
        .checked_add(limit)
        .is_none_or(|cutoff| facts.now < cutoff)
    {
        return keep(KeepReason::RecentActivity);
    }
    ERASE
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFacts {
    pub session_id: String,
    pub started_by: Option<String>,
    pub facts: Facts,
}

/// A kept session keeps its whole ancestry; every other session is decided alone.
#[must_use]
pub fn retention_plan(sessions: &[SessionFacts]) -> Vec<(String, Decision)> {
    let mut index: RapidHashMap<&str, usize> = RapidHashMap::new();
    for (position, session) in sessions.iter().enumerate() {
        index.insert(session.session_id.as_str(), position);
    }
    let mut stack: Vec<usize> = Vec::new();
    let mut decisions: Vec<Decision> = sessions
        .iter()
        .enumerate()
        .map(|(position, session)| {
            let decision = retention_decision(&Facts {
                kept_parent: Some(false),
                ..session.facts
            });
            if !decision.delete {
                stack.push(position);
            }
            decision
        })
        .collect();
    while let Some(current) = stack.pop() {
        let parent = sessions[current]
            .started_by
            .as_deref()
            .and_then(|parent| index.get(parent).copied());
        let Some(parent) = parent else {
            continue;
        };
        if decisions[parent].delete {
            decisions[parent] = retention_decision(&Facts {
                kept_parent: Some(true),
                ..sessions[parent].facts
            });
            stack.push(parent);
        }
    }
    sessions
        .iter()
        .zip(decisions)
        .map(|(session, decision)| (session.session_id.clone(), decision))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_decision_matches_the_lean_owner() {
        use gents_lean_vocab::families::session_retention_decision as family;

        family::replay(|input: &family::Facts| {
            let decision = retention_decision(&Facts {
                limit: input.limit,
                live_request: input.live_request,
                open_work: input.open_work,
                active_goal: input.active_goal,
                named_by: input.named_by,
                kept_parent: input.kept_parent,
                last_activity: input.last_activity,
                now: input.now,
            });
            family::Decision {
                delete: decision.delete,
                reason: decision.reason,
            }
        });
    }

    #[test]
    fn retention_plan_matches_the_lean_owner() {
        use gents_lean_vocab::families::session_retention_plan as family;

        family::replay(|input: &Vec<family::SessionFacts>| {
            let sessions: Vec<SessionFacts> = input
                .iter()
                .map(|row| SessionFacts {
                    session_id: row.id.to_string(),
                    started_by: row.started_by.map(|id| id.to_string()),
                    facts: Facts {
                        limit: row.facts.limit,
                        live_request: row.facts.live_request,
                        open_work: row.facts.open_work,
                        active_goal: row.facts.active_goal,
                        named_by: row.facts.named_by,
                        kept_parent: row.facts.kept_parent,
                        last_activity: row.facts.last_activity,
                        now: row.facts.now,
                    },
                })
                .collect();
            retention_plan(&sessions)
                .into_iter()
                .map(|(session_id, decision)| family::PlanRow {
                    session_id: session_id.parse().unwrap(),
                    decision: family::Decision {
                        delete: decision.delete,
                        reason: decision.reason,
                    },
                })
                .collect()
        });
    }
}
