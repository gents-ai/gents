//! Which finished sessions may be deleted. Lean `Proofs.Session.Retention`.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepReason {
    NoLimit,
    Unknown,
    LiveRequest,
    OpenWork,
    ActiveGoal,
    NamedBy,
    KeptParent,
    RecentActivity,
}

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
}
