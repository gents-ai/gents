use chrono::{DateTime, Utc};
use gents_protocol::{
    goal_control::SessionGoalObservation,
    row::{AgentRequestRow, MailboxItemRow, QuestionRow},
    session::SessionRequestObservation,
};

/// The caller supplies the verified runtime Goal observation and the session's
/// current request observation. Missing signed ancestry establishes no wait.
/// Mailbox questions and core questions both hold the Goal.
pub fn awaiting_goal_question_ids(
    observation: &SessionGoalObservation,
    latest: &SessionRequestObservation,
    requests: &[AgentRequestRow],
    items: &[MailboxItemRow],
    questions: &[QuestionRow],
    now: DateTime<Utc>,
) -> Vec<String> {
    let Some(goal) = observation
        .goal
        .as_ref()
        .filter(|goal| goal.snapshot.status == "active")
    else {
        return Vec::new();
    };
    let Some(parent) = requests.iter().find(|request| {
        request.doc_id.as_deref() == Some(latest.request_doc_id.as_str())
            && request.request_id == latest.request_id
            && request.node_did.as_deref() == Some(observation.node_did.as_str())
            && request.session_id.as_deref() == Some(observation.session_id.as_str())
            && request.requester_did == observation.requester_did
            && request.lifecycle_state == Some(latest.lifecycle_state)
    }) else {
        return Vec::new();
    };
    let mut ids = gents_session::session::mailbox::awaiting_question_ids(items, parent, now);
    ids.extend(gents_session::session::question::awaiting_question_ids(
        questions, parent,
    ));
    if ids.is_empty() {
        return ids;
    }
    let Ok(members) = super::request_head::authenticated_goal_request_members(
        &observation.node_did,
        &observation.session_id,
        &latest.request_doc_id,
        requests,
    ) else {
        return Vec::new();
    };
    if goal.assignment_root_request_doc_id.is_none()
        || members.entry.doc_id.is_none()
        || !super::request_assignment::entry_matches_assignment(
            &goal.snapshot.goal_id,
            goal.assignment_root_request_doc_id.as_deref(),
            members.entry,
        )
    {
        return Vec::new();
    }
    ids
}

#[cfg(test)]
mod pushdown_tests;
