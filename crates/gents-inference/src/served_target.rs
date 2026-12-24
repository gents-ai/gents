use gents_documents::InferenceProfile;
use gents_protocol::provider_limit::ProviderLimitVerdict;
use gents_protocol::served_target::{ServedTarget, ServedTurn, SwitchReason, SwitchReasonKind};
use gents_store::config_client::ConfigRead;
use rapidhash::{HashMapExt, RapidHashMap};
use serde::{Deserialize, Serialize};

use crate::views::activity::InferenceCallRow;
use crate::views::profiles::ProfileList;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnAttempt {
    pub target: Option<ServedTarget>,
    pub reached_provider: bool,
    pub usage_limited: bool,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnAttempts {
    pub attempts: Vec<TurnAttempt>,
    pub notify_on_switch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTargetProjection {
    pub served: Option<ServedTarget>,
    pub switched_from: Option<ServedTarget>,
    pub reason: Option<SwitchReason>,
    pub show_notice: bool,
}

fn served_target(attempts: &[TurnAttempt]) -> Option<ServedTarget> {
    attempts
        .iter()
        .rev()
        .find(|attempt| attempt.reached_provider && attempt.target.is_some())
        .and_then(|attempt| attempt.target.clone())
}

fn switch_reason(previous: &ServedTarget, history: &[TurnAttempts]) -> SwitchReason {
    match history
        .iter()
        .rev()
        .flat_map(|turn| turn.attempts.iter().rev())
        .find(|attempt| {
            attempt.target.as_ref() == Some(previous)
                && (attempt.reached_provider || attempt.usage_limited)
        }) {
        Some(attempt) if attempt.usage_limited => SwitchReason {
            kind: SwitchReasonKind::UsageLimit,
            backend_id: previous.backend_id.clone(),
            resets_at: attempt.resets_at.clone(),
        },
        _ => SwitchReason {
            kind: SwitchReasonKind::TargetChanged,
            backend_id: previous.backend_id.clone(),
            resets_at: None,
        },
    }
}

pub fn project_turn_targets(turns: &[TurnAttempts]) -> Vec<TurnTargetProjection> {
    let mut previous: Option<ServedTarget> = None;
    let mut projections = Vec::with_capacity(turns.len());
    for (i, turn) in turns.iter().enumerate() {
        let Some(current) = served_target(&turn.attempts) else {
            projections.push(TurnTargetProjection {
                served: None,
                switched_from: None,
                reason: None,
                show_notice: false,
            });
            continue;
        };
        let (switched_from, reason, show_notice) = match previous.as_ref() {
            Some(before) if *before != current => (
                Some(before.clone()),
                Some(switch_reason(before, &turns[..=i])),
                turn.notify_on_switch,
            ),
            _ => (None, None, false),
        };
        previous = Some(current.clone());
        projections.push(TurnTargetProjection {
            served: Some(current),
            switched_from,
            reason,
            show_notice,
        });
    }
    projections
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn attempt_from_call(row: &InferenceCallRow) -> TurnAttempt {
    let target = nonempty(row.backend_id.as_deref()).and_then(|backend_id| {
        nonempty(row.model_name.as_deref()).map(|model_name| ServedTarget {
            backend_id: backend_id.to_owned(),
            model_name: model_name.to_owned(),
        })
    });
    let reached_provider =
        row.started_at.is_some() || matches!(row.call_state.as_str(), "running" | "completed");
    let usage_limited =
        row.provider_limit.as_deref() == Some(ProviderLimitVerdict::UsageLimited.as_str());
    TurnAttempt {
        target,
        reached_provider,
        usage_limited,
        resets_at: usage_limited
            .then(|| row.provider_limit_resets_at.clone())
            .flatten(),
    }
}

fn notify_on_switch(rows: &[&InferenceCallRow], profiles: &[InferenceProfile]) -> bool {
    rows.iter()
        .rev()
        .find_map(|row| {
            let profile_id = nonempty(row.profile_id.as_deref())?;
            profiles
                .iter()
                .find(|profile| {
                    profile.profile_id == profile_id && profile.node_did == row.node_did
                })
                .map(|profile| profile.notify_on_switch.unwrap_or(true))
        })
        .unwrap_or(true)
}

fn format_reset(value: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(value) {
        Ok(at) => format!(", resets {}", at.format("%H:%M")),
        Err(_) => format!(", resets {value}"),
    }
}

fn switch_notice(
    served: &ServedTarget,
    switched_from: Option<&ServedTarget>,
    reason: Option<&SwitchReason>,
) -> Option<String> {
    let reason = reason?;
    match reason.kind {
        SwitchReasonKind::UsageLimit => {
            let reset = reason
                .resets_at
                .as_deref()
                .map(format_reset)
                .unwrap_or_default();
            Some(format!(
                "Switched to {} / {}: {} usage limit{}.",
                served.backend_id, served.model_name, reason.backend_id, reset
            ))
        }
        SwitchReasonKind::TargetChanged => {
            let from = switched_from?;
            Some(format!(
                "Switched to {} / {} from {} / {}: configured target changed.",
                served.backend_id, served.model_name, from.backend_id, from.model_name
            ))
        }
    }
}

fn call_order(row: &InferenceCallRow) -> (&str, i64, i64, &str) {
    (
        row.queued_at.as_deref().unwrap_or_default(),
        row.call_seq.unwrap_or(i64::MAX),
        row.attempt.unwrap_or(i64::MAX),
        &row.call_id,
    )
}

pub fn project_served_turns(
    calls: &[InferenceCallRow],
    profiles: &[InferenceProfile],
) -> Vec<ServedTurn> {
    let mut ordered = calls.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|&row| call_order(row));

    let mut groups: Vec<(&str, Vec<&InferenceCallRow>)> = Vec::new();
    let mut indexes = RapidHashMap::new();
    for row in ordered {
        let key = row
            .request_doc_id
            .as_deref()
            .or(row.request_id.as_deref())
            .unwrap_or(&row.call_id);
        let index = match indexes.get(key).copied() {
            Some(index) => index,
            None => {
                let index = groups.len();
                indexes.insert(key, index);
                groups.push((key, Vec::new()));
                index
            }
        };
        groups[index].1.push(row);
    }

    let turns = groups
        .iter()
        .map(|(_, rows)| TurnAttempts {
            attempts: rows.iter().map(|row| attempt_from_call(row)).collect(),
            notify_on_switch: notify_on_switch(rows, profiles),
        })
        .collect::<Vec<_>>();
    let projections = project_turn_targets(&turns);
    groups
        .into_iter()
        .zip(projections)
        .filter_map(|((key, rows), projection)| {
            let served = projection.served?;
            let request_id = rows
                .iter()
                .rev()
                .find_map(|row| row.request_id.as_deref())
                .unwrap_or(key)
                .to_owned();
            let notice = projection
                .show_notice
                .then(|| {
                    switch_notice(
                        &served,
                        projection.switched_from.as_ref(),
                        projection.reason.as_ref(),
                    )
                })
                .flatten();
            Some(ServedTurn {
                request_id,
                backend_id: served.backend_id,
                model_name: served.model_name,
                switched_from: projection.switched_from,
                switch_reason: projection.reason,
                notice,
            })
        })
        .collect()
}

pub async fn load_session_turn_targets(
    reader: &dyn ConfigRead,
    node_did: &str,
    session_id: &str,
) -> std::result::Result<Vec<ServedTurn>, gents_store::views::ViewError> {
    let calls = crate::views::activity::InferenceCalls::new(node_did).session_targets(session_id);
    let profiles = ProfileList::new(node_did);
    let (calls, profiles) = gents_store::views::read_views(reader, &(calls, profiles)).await?;
    let profiles = profiles
        .into_iter()
        .map(|row| row.profile)
        .collect::<Vec<_>>();
    Ok(project_served_turns(&calls, &profiles))
}

#[cfg(test)]
mod tests {
    use gents_protocol::served_target::SwitchReasonKind;

    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn call(
        request_id: &str,
        call_seq: i64,
        backend_id: &str,
        model_name: &str,
        state: &str,
        started: bool,
        provider_limit: Option<&str>,
        resets_at: Option<&str>,
    ) -> InferenceCallRow {
        serde_json::from_value(serde_json::json!({
            "call_id": format!("{request_id}-{call_seq}"),
            "call_seq": call_seq,
            "attempt": 1,
            "node_did": "did:node",
            "session_id": "session",
            "request_id": request_id,
            "request_doc_id": format!("doc-{request_id}"),
            "backend_id": backend_id,
            "profile_id": "main",
            "call_state": state,
            "call_kind": "inference",
            "model_name": model_name,
            "provider_limit": provider_limit,
            "provider_limit_resets_at": resets_at,
            "queued_at": format!("2026-12-18T17:00:{call_seq:02}Z"),
            "started_at": started.then_some("2026-12-18T17:00:01Z"),
        }))
        .unwrap()
    }

    fn profile(notify_on_switch: Option<bool>) -> InferenceProfile {
        InferenceProfile {
            node_did: "did:node".into(),
            profile_id: "main".into(),
            backend_id: "zai-glm".into(),
            model_name: "glm-5.3".into(),
            notify_on_switch,
            ..Default::default()
        }
    }

    #[test]
    fn a_usage_limit_switch_within_a_turn_produces_one_named_notice() {
        let calls = [
            call("r1", 1, "zai-glm", "glm-5.3", "completed", true, None, None),
            call(
                "r2",
                2,
                "zai-glm",
                "glm-5.3",
                "failed",
                true,
                Some("usage_limited"),
                Some("2026-12-18T18:00:00Z"),
            ),
            call(
                "r2",
                3,
                "opencode-go",
                "kimi-k3.1-pro",
                "completed",
                true,
                None,
                None,
            ),
        ];
        let targets = project_served_turns(&calls, &[profile(None)]);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].request_id, "r1");
        assert_eq!(targets[0].notice, None);
        let switched = &targets[1];
        assert_eq!(switched.request_id, "r2");
        assert_eq!(switched.backend_id, "opencode-go");
        assert_eq!(switched.model_name, "kimi-k3.1-pro");
        assert_eq!(
            switched
                .switched_from
                .as_ref()
                .map(|target| target.backend_id.as_str()),
            Some("zai-glm")
        );
        assert_eq!(
            switched.switch_reason.as_ref().map(|reason| reason.kind),
            Some(SwitchReasonKind::UsageLimit)
        );
        assert_eq!(
            switched.notice.as_deref(),
            Some("Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00.")
        );
        assert_eq!(
            targets
                .iter()
                .filter(|target| target.notice.is_some())
                .count(),
            1
        );
    }

    #[test]
    fn a_pre_provider_failure_does_not_replace_the_served_target() {
        let calls = [
            call(
                "r1",
                1,
                "backend-a",
                "model-a",
                "completed",
                true,
                None,
                None,
            ),
            call("r2", 2, "backend-b", "model-b", "failed", false, None, None),
            call(
                "r3",
                3,
                "backend-a",
                "model-a",
                "completed",
                true,
                None,
                None,
            ),
        ];
        let targets = project_served_turns(&calls, &[profile(None)]);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].request_id, "r1");
        assert_eq!(targets[1].request_id, "r3");
        assert!(targets.iter().all(|target| target.notice.is_none()));
    }

    #[test]
    fn notify_off_suppresses_only_the_notice() {
        let calls = [
            call(
                "r1",
                1,
                "backend-a",
                "model-a",
                "completed",
                true,
                None,
                None,
            ),
            call(
                "r2",
                2,
                "backend-b",
                "model-b",
                "completed",
                true,
                None,
                None,
            ),
        ];
        let targets = project_served_turns(&calls, &[profile(Some(false))]);
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().all(|target| target.notice.is_none()));
        assert_eq!(
            targets[1].switch_reason.as_ref().map(|reason| reason.kind),
            Some(SwitchReasonKind::TargetChanged)
        );
        assert_eq!(
            targets[1]
                .switched_from
                .as_ref()
                .map(|target| target.backend_id.as_str()),
            Some("backend-a")
        );
    }

    #[test]
    fn an_unchanged_target_produces_no_notice() {
        let calls = [
            call(
                "r1",
                1,
                "backend-a",
                "model-a",
                "completed",
                true,
                None,
                None,
            ),
            call(
                "r2",
                2,
                "backend-a",
                "model-a",
                "completed",
                true,
                None,
                None,
            ),
        ];
        let targets = project_served_turns(&calls, &[profile(None)]);
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().all(|target| target.notice.is_none()));
    }

    #[test]
    fn a_later_success_overrides_an_earlier_usage_limit_as_the_switch_reason() {
        let calls = [
            call(
                "r1",
                1,
                "backend-a",
                "model-a",
                "completed",
                true,
                None,
                None,
            ),
            call(
                "r2",
                2,
                "backend-a",
                "model-a",
                "failed",
                true,
                Some("usage_limited"),
                Some("2026-12-18T18:00:00Z"),
            ),
            call(
                "r2",
                3,
                "backend-a",
                "model-a",
                "completed",
                true,
                None,
                None,
            ),
            call(
                "r3",
                4,
                "backend-b",
                "model-b",
                "completed",
                true,
                None,
                None,
            ),
        ];
        let targets = project_served_turns(&calls, &[profile(None)]);
        assert_eq!(targets.len(), 3);
        assert_eq!(
            targets[2].switch_reason.as_ref().map(|reason| reason.kind),
            Some(SwitchReasonKind::TargetChanged)
        );
        assert_eq!(
            targets[2].notice.as_deref(),
            Some(
                "Switched to backend-b / model-b from backend-a / model-a: configured target changed."
            )
        );
    }
}
