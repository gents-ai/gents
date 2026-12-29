use chrono::{DateTime, Utc};
pub use gents_protocol::row::AgentRequestRow as LivenessRequestRow;
use gents_toolcalls::call::lifecycle::deadline_at_is_expired;
use rapidhash::RapidHashSet;
use serde::{Deserialize, Deserializer, Serialize};

fn null_string_as_empty<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Deserialize)]
pub struct LivenessToolCallRow {
    #[serde(default, deserialize_with = "null_string_as_empty")]
    pub request_id: String,
    #[serde(default, deserialize_with = "null_string_as_empty")]
    pub node_did: String,
    #[serde(default, deserialize_with = "null_string_as_empty")]
    pub tool_call_id: String,
    #[serde(default, deserialize_with = "null_string_as_empty")]
    pub tool_name: String,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub deadline_at: Option<String>,
    #[serde(default)]
    pub await_mode: Option<String>,
}

/// Activity rows are append-only and timestamped once; including completed
/// activity keeps progress monotonic across successful observations.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LivenessActivityRow {
    #[serde(default)]
    pub request_doc_id: Option<String>,
    /// Activity from another principal cannot establish this request's progress.
    #[serde(default)]
    pub node_did: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
}

impl LivenessActivityRow {
    fn latest_at(&self) -> Option<DateTime<Utc>> {
        [&self.started_at, &self.completed_at, &self.ended_at]
            .into_iter()
            .filter_map(|value| parse_optional_rfc3339(value.as_deref()))
            .max()
    }
}

#[derive(Default)]
pub(crate) struct LivenessActivity<'a> {
    pub rows: Vec<LivenessActivityRow>,
    pub completed: RapidHashSet<ActivityKey<'a>>,
}

/// The request whose activity is read: its rows are those filed under its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ActivityKey<'a> {
    pub request_doc_id: &'a str,
    pub node_did: &'a str,
    pub session_id: &'a str,
}

pub(crate) fn activity_request_key(row: &LivenessRequestRow) -> Option<ActivityKey<'_>> {
    let key = ActivityKey {
        request_doc_id: row.doc_id.as_deref()?.trim(),
        node_did: row.node_did.as_deref()?.trim(),
        session_id: row.session_id.as_deref()?.trim(),
    };
    [key.request_doc_id, key.node_did, key.session_id]
        .iter()
        .all(|part| !part.is_empty())
        .then_some(key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressObservation {
    Observed,
    Unavailable,
}

fn progress_observation(request_scoped: bool, read_completed: bool) -> ProgressObservation {
    if request_scoped && read_completed {
        ProgressObservation::Observed
    } else {
        ProgressObservation::Unavailable
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RuntimeLivenessSnapshot {
    pub active_request_ids: Vec<String>,
    pub expired_processing_count: i64,
    pub requests: Vec<ActiveRequest>,
    pub active_tool_calls: Vec<ActiveToolCall>,
    pub active_native_executors_available: bool,
    pub active_native_executors: Vec<gents_session::exec::status::NativeExecutorStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveRequest {
    pub request_id: String,
    pub claimed_at: Option<String>,
    pub deadline: Option<String>,
    pub deadline_expired: bool,
    pub deadline_age_ms: Option<i64>,
    pub last_progress_at: Option<DateTime<Utc>>,
    pub last_progress_age_ms: Option<i64>,
    pub progress_observation: ProgressObservation,
    pub request_hop: i64,
    pub caused_by_parent_request_id: Option<String>,
    pub caused_by_trigger_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveToolCall {
    pub request_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub started_at: Option<String>,
    pub deadline_at: Option<String>,
    pub await_mode: Option<String>,
    pub running_age_ms: i64,
    pub deadline_expired: bool,
}

pub(crate) fn compute_request_liveness_summary(
    now: DateTime<Utc>,
    local_node_did: &str,
    requests: &[LivenessRequestRow],
    tool_calls: Vec<LivenessToolCallRow>,
    activity: LivenessActivity<'_>,
) -> RuntimeLivenessSnapshot {
    let local_node_did = local_node_did.trim();
    let local_request_count = requests
        .iter()
        .filter(|row| {
            owns_liveness_row(local_node_did, row.node_did.as_deref().unwrap_or_default())
        })
        .count();

    let active_tool_calls: Vec<ActiveToolCall> = tool_calls
        .iter()
        .filter(|row| owns_liveness_row(local_node_did, &row.node_did))
        .map(|row| {
            let started_at = parse_optional_rfc3339(row.started_at.as_deref());
            let deadline_at = parse_optional_rfc3339(row.deadline_at.as_deref());
            let running_age_ms = started_at
                .map(|started| millis_between(started, now).max(0))
                .unwrap_or(0);
            let deadline_expired = deadline_at_is_expired(now, deadline_at);
            ActiveToolCall {
                request_id: row.request_id.clone(),
                tool_call_id: row.tool_call_id.clone(),
                tool_name: row.tool_name.clone(),
                started_at: row.started_at.clone(),
                deadline_at: row.deadline_at.clone(),
                await_mode: row.await_mode.clone(),
                running_age_ms,
                deadline_expired,
            }
        })
        .collect();

    let mut active_request_ids = Vec::with_capacity(local_request_count);
    let mut request_views = Vec::with_capacity(local_request_count);
    let mut expired_processing_count = 0i64;

    for row in requests.iter().filter(|row| {
        owns_liveness_row(local_node_did, row.node_did.as_deref().unwrap_or_default())
    }) {
        active_request_ids.push(row.request_id.clone());
        let claimed_at = parse_optional_rfc3339(row.claimed_at.as_deref());
        let deadline = parse_optional_rfc3339(row.deadline.as_deref());
        let deadline_expired = deadline_at_is_expired(now, deadline);
        if deadline_expired {
            expired_processing_count += 1;
        }
        let deadline_age_ms = deadline.map(|deadline| millis_between(deadline, now));

        let request_key = activity_request_key(row);
        let observed_key = request_key.filter(|key| activity.completed.contains(key));
        let progress_observation =
            progress_observation(request_key.is_some(), observed_key.is_some());
        let progress_at = match progress_observation {
            ProgressObservation::Observed => activity
                .rows
                .iter()
                .filter(|activity| {
                    observed_key.is_some_and(|key| {
                        activity.request_doc_id.as_deref().map(str::trim)
                            == Some(key.request_doc_id)
                            && activity.node_did.as_deref().map(str::trim) == Some(key.node_did)
                    })
                })
                .filter_map(LivenessActivityRow::latest_at)
                .max()
                .or(claimed_at),
            ProgressObservation::Unavailable => None,
        };
        let last_progress_age_ms = progress_at.map(|progress| millis_between(progress, now).max(0));

        request_views.push(ActiveRequest {
            request_id: row.request_id.clone(),
            claimed_at: row.claimed_at.clone(),
            deadline: row.deadline.clone(),
            deadline_expired,
            deadline_age_ms,
            last_progress_at: progress_at,
            last_progress_age_ms,
            progress_observation,
            request_hop: row.request_hop.unwrap_or(0),
            caused_by_parent_request_id: row.caused_by_parent_request_id.clone(),
            caused_by_trigger_kind: row.caused_by_trigger_kind.clone(),
        });
    }

    RuntimeLivenessSnapshot {
        active_request_ids,
        expired_processing_count,
        requests: request_views,
        active_tool_calls,
        active_native_executors_available: false,
        active_native_executors: Vec::new(),
    }
}

pub fn with_active_native_executors(
    mut snapshot: RuntimeLivenessSnapshot,
    active_native_executors: Vec<gents_session::exec::status::NativeExecutorStatus>,
) -> RuntimeLivenessSnapshot {
    snapshot.active_native_executors_available = true;
    snapshot.active_native_executors = active_native_executors;
    snapshot
}

fn parse_optional_rfc3339(value: Option<&str>) -> Option<DateTime<Utc>> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn owns_liveness_row(local_node_did: &str, row_node_did: &str) -> bool {
    local_node_did.is_empty() || row_node_did.trim() == local_node_did
}

fn millis_between(earlier: DateTime<Utc>, later: DateTime<Utc>) -> i64 {
    later.signed_duration_since(earlier).num_milliseconds()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn activity_read_completeness_matches_the_model() {
        gents_lean_vocab::families::status_progress_activity_observed::replay(|inputs| {
            progress_observation(inputs.request_scoped, inputs.read_completed)
                == ProgressObservation::Observed
        });
    }

    #[test]
    fn reported_progress_matches_the_model() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum ProgressSource {
            None,
            Claim,
            Activity,
        }

        let reference_now = now();
        for (claim_offset_secs, activity_start_secs, activity_end_secs) in
            [(-120, -20, -15), (-10, -30, -25)]
        {
            let claim_at = reference_now + chrono::Duration::seconds(claim_offset_secs);
            let activity_at = reference_now + chrono::Duration::seconds(activity_end_secs);
            let expected_claim_age = millis_between(claim_at, reference_now).max(0);
            let expected_activity_age = millis_between(activity_at, reference_now).max(0);
            gents_lean_vocab::families::status_progress_reported_progress::replay::<ProgressSource>(
                |inputs| {
                    let completed_row = request("req-1", claim_offset_secs, 600);
                    let mut row = request("req-1", claim_offset_secs, 600);
                    if !inputs.request_scoped {
                        row.doc_id = None;
                    }
                    if !inputs.has_claim {
                        row.claimed_at = None;
                    }
                    let activity = LivenessActivity {
                        rows: if inputs.has_activity {
                            vec![tool_activity(
                                "req-1",
                                activity_start_secs,
                                Some(activity_end_secs),
                            )]
                        } else {
                            Vec::new()
                        },
                        completed: if inputs.read_completed {
                            activity_request_key(&completed_row).into_iter().collect()
                        } else {
                            RapidHashSet::default()
                        },
                    };
                    let snapshot = compute_request_liveness_summary(
                        reference_now,
                        "did:test:local",
                        &[row],
                        Vec::new(),
                        activity,
                    );
                    let req = &snapshot.requests[0];
                    match (req.last_progress_at, req.last_progress_age_ms) {
                        (None, None) => ProgressSource::None,
                        (Some(at), Some(age)) if at == claim_at && age == expected_claim_age => {
                            ProgressSource::Claim
                        }
                        (Some(at), Some(age))
                            if at == activity_at && age == expected_activity_age =>
                        {
                            ProgressSource::Activity
                        }
                        other => panic!("unexpected reported progress {other:?} for {inputs:?}"),
                    }
                },
            );
        }
    }

    fn now() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(2026, 5, 13, 12, 0, 0).unwrap()
    }

    fn iso(offset_secs: i64) -> String {
        (now() + chrono::Duration::seconds(offset_secs)).to_rfc3339()
    }

    fn request(
        request_id: &str,
        claimed_offset_secs: i64,
        deadline_offset_secs: i64,
    ) -> LivenessRequestRow {
        serde_json::from_value(serde_json::json!({
            "_docID": format!("doc-{request_id}"),
            "request_id": request_id,
            "node_did": "did:test:local",
            "session_id": "session",
            "claimed_at": iso(claimed_offset_secs),
            "deadline": iso(deadline_offset_secs),
        }))
        .expect("canonical AgentRequest liveness row")
    }

    fn tool_call(
        request_id: &str,
        tool_call_id: &str,
        tool_name: &str,
        started_offset_secs: i64,
        deadline_offset_secs: Option<i64>,
        await_mode: Option<&str>,
    ) -> LivenessToolCallRow {
        LivenessToolCallRow {
            request_id: request_id.to_string(),
            node_did: "did:test:local".to_string(),
            tool_call_id: tool_call_id.to_string(),
            tool_name: tool_name.to_string(),
            started_at: Some(iso(started_offset_secs)),
            deadline_at: deadline_offset_secs.map(iso),
            await_mode: await_mode.map(str::to_string),
        }
    }

    #[test]
    fn expired_processing_count_counts_requests_with_past_deadline() {
        let requests = vec![
            request("req-expired", -120, -30),
            request("req-fresh", -10, 60),
        ];
        let snapshot = compute_request_liveness_summary(
            now(),
            "did:test:local",
            &requests,
            Vec::new(),
            LivenessActivity::default(),
        );

        assert_eq!(snapshot.expired_processing_count, 1);
        assert!(snapshot
            .active_request_ids
            .iter()
            .any(|id| id == "req-expired"));
        let expired = snapshot
            .requests
            .iter()
            .find(|r| r.request_id == "req-expired")
            .expect("expired request must appear in snapshot");
        assert!(
            expired.deadline_expired,
            "deadline should be flagged expired"
        );
        let fresh = snapshot
            .requests
            .iter()
            .find(|r| r.request_id == "req-fresh")
            .expect("fresh request must appear in snapshot");
        assert!(
            !fresh.deadline_expired,
            "fresh deadline must not be flagged"
        );
    }

    fn tool_activity(
        request_id: &str,
        started_offset_secs: i64,
        completed_offset_secs: Option<i64>,
    ) -> LivenessActivityRow {
        LivenessActivityRow {
            request_doc_id: Some(format!("doc-{request_id}")),
            node_did: Some("did:test:local".to_string()),
            started_at: Some(iso(started_offset_secs)),
            completed_at: completed_offset_secs.map(iso),
            ended_at: None,
        }
    }

    fn inference_activity(
        request_id: &str,
        started_offset_secs: i64,
        ended_offset_secs: Option<i64>,
    ) -> LivenessActivityRow {
        LivenessActivityRow {
            request_doc_id: Some(format!("doc-{request_id}")),
            node_did: Some("did:test:local".to_string()),
            started_at: Some(iso(started_offset_secs)),
            completed_at: None,
            ended_at: ended_offset_secs.map(iso),
        }
    }

    fn progress_age_ms(
        at: chrono::DateTime<chrono::Utc>,
        tools: Vec<LivenessToolCallRow>,
        activity: Vec<LivenessActivityRow>,
    ) -> i64 {
        let snapshot = compute_request_liveness_summary(
            at,
            "did:test:local",
            &[request("req-1", -300, 600)],
            tools,
            LivenessActivity {
                rows: activity,
                completed: activity_request_key(&request("req-1", -300, 600))
                    .into_iter()
                    .collect(),
            },
        );
        snapshot.requests[0]
            .last_progress_age_ms
            .expect("observed request with claim has progress age")
    }

    #[test]
    fn last_progress_age_ms_uses_running_tool_start_over_claimed_at() {
        let age = progress_age_ms(
            now(),
            vec![tool_call("req-1", "tc-1", "bash", -10, Some(60), None)],
            vec![tool_activity("req-1", -10, None)],
        );
        assert_eq!(age, 10_000, "running tool started 10s ago beats claim");
    }

    #[test]
    fn last_progress_age_ms_uses_newest_completed_tool_call_with_none_active() {
        let activity = (0..200)
            .map(|i| tool_activity("req-1", -290 + i, Some(-289 + i)))
            .chain([tool_activity("req-1", -8, Some(-4))])
            .collect();
        let age = progress_age_ms(now(), Vec::new(), activity);
        assert_eq!(
            age, 4_000,
            "newest completion (4s ago) is progress, not claimed_at (300s ago)"
        );
    }

    #[test]
    fn in_flight_inference_between_tool_batches_is_not_stale() {
        let activity = vec![
            tool_activity("req-1", -120, Some(-90)),
            inference_activity("req-1", -80, Some(-60)),
            inference_activity("req-1", -3, None),
        ];
        let age = progress_age_ms(now(), Vec::new(), activity);
        assert_eq!(age, 3_000, "in-flight inference started 3s ago");
    }

    #[test]
    fn foreign_request_activity_does_not_count_as_progress() {
        let mut other = tool_activity("req-other", -1, Some(0));
        other.request_doc_id = Some("doc-req-other".to_string());
        let age = progress_age_ms(now(), Vec::new(), vec![other]);
        assert_eq!(age, 300_000, "only this request's activity counts");
    }

    #[test]
    fn foreign_principal_row_on_same_request_doc_does_not_count_as_progress() {
        let mut foreign_tool = tool_activity("req-1", -2, Some(-1));
        foreign_tool.node_did = Some("did:test:foreign".to_string());
        let mut foreign_inference = inference_activity("req-1", -1, None);
        foreign_inference.node_did = Some("did:test:foreign".to_string());
        let own = tool_activity("req-1", -100, Some(-90));
        let age = progress_age_ms(
            now(),
            Vec::new(),
            vec![own, foreign_tool, foreign_inference],
        );
        assert_eq!(
            age, 90_000,
            "a newer row by another principal naming the same request doc is ignored"
        );
    }

    #[test]
    fn progress_never_moves_back_in_time_across_samples() {
        let running_read = || vec![tool_call("req-1", "tc-1", "read", -1, None, None)];
        let samples = vec![
            (0, running_read(), vec![tool_activity("req-1", -1, None)]),
            (5, Vec::new(), vec![tool_activity("req-1", -1, Some(2))]),
            (
                10,
                Vec::new(),
                vec![
                    tool_activity("req-1", -1, Some(2)),
                    inference_activity("req-1", 6, None),
                ],
            ),
            (
                20,
                Vec::new(),
                vec![
                    tool_activity("req-1", -1, Some(2)),
                    inference_activity("req-1", 6, Some(18)),
                ],
            ),
            (
                25,
                Vec::new(),
                vec![
                    tool_activity("req-1", -1, Some(2)),
                    inference_activity("req-1", 6, Some(18)),
                    tool_activity("req-1", 21, Some(24)),
                ],
            ),
        ];
        let mut previous_progress_at = None;
        for (offset, running, activity) in samples {
            let sample_at = now() + chrono::Duration::seconds(offset);
            let age = progress_age_ms(sample_at, running, activity);
            assert!(
                age <= 5_000,
                "sample +{offset}s: advancing request aged {age}ms"
            );
            let progress_at = sample_at - chrono::Duration::milliseconds(age);
            if let Some(previous) = previous_progress_at {
                assert!(
                    progress_at >= previous,
                    "sample +{offset}s: progress moved back from {previous} to {progress_at}"
                );
            }
            previous_progress_at = Some(progress_at);
        }
    }

    #[test]
    fn last_progress_uses_claimed_at_only_when_activity_was_observed_empty() {
        let requests = vec![request("req-1", -45, 60)];
        let observed = compute_request_liveness_summary(
            now(),
            "did:test:local",
            &requests,
            Vec::new(),
            LivenessActivity {
                rows: Vec::new(),
                completed: activity_request_key(&requests[0]).into_iter().collect(),
            },
        );
        let req = &observed.requests[0];
        assert_eq!(req.progress_observation, ProgressObservation::Observed);
        assert_eq!(req.last_progress_age_ms, Some(45_000));
        assert_eq!(
            req.last_progress_at,
            Some(now() - chrono::Duration::seconds(45))
        );

        let unobserved = compute_request_liveness_summary(
            now(),
            "did:test:local",
            &requests,
            Vec::new(),
            LivenessActivity {
                rows: vec![tool_activity("req-1", -5, Some(-2))],
                completed: RapidHashSet::default(),
            },
        );
        let req = &unobserved.requests[0];
        assert_eq!(req.progress_observation, ProgressObservation::Unavailable);
        assert_eq!(req.last_progress_at, None);
        assert_eq!(req.last_progress_age_ms, None);
        assert_eq!(req.claimed_at, Some(iso(-45)));
    }

    #[test]
    fn foreign_processing_requests_do_not_count_as_active_or_expired() {
        let mut foreign = request("req-foreign", -120, -30);
        foreign.node_did = Some("did:test:foreign".to_string());
        let requests = vec![request("req-local", -120, -30), foreign];

        let snapshot = compute_request_liveness_summary(
            now(),
            "did:test:local",
            &requests,
            Vec::new(),
            LivenessActivity::default(),
        );

        assert_eq!(snapshot.expired_processing_count, 1);
        assert_eq!(snapshot.active_request_ids, vec!["req-local".to_string()]);
        assert_eq!(snapshot.requests.len(), 1);
        assert_eq!(snapshot.requests[0].request_id, "req-local");
    }

    #[test]
    fn foreign_running_tool_calls_are_ignored() {
        let requests = vec![request("req-local", -45, 60)];
        let mut foreign_tool = tool_call("req-foreign", "tc-foreign", "bash", -30, None, None);
        foreign_tool.node_did = "did:test:foreign".to_string();
        let tools = vec![
            tool_call("req-local", "tc-local", "glob", -30, None, None),
            foreign_tool,
        ];

        let snapshot = compute_request_liveness_summary(
            now(),
            "did:test:local",
            &requests,
            tools,
            LivenessActivity::default(),
        );

        assert_eq!(snapshot.active_tool_calls.len(), 1);
        assert_eq!(snapshot.active_tool_calls[0].tool_call_id, "tc-local");
    }
}
