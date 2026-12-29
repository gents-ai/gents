//! Goal document row model and native commit-history reconstruction, shared by
//! observation (`gents-observe`) and Goal automation (`gents-automation`).

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_protocol::goal::{GoalLimits, GoalSnapshot, GOAL_FIELDS};
use gents_protocol::goal_status::GoalStatus;
use gents_store::config_client::ConfigRead;
use gents_store::graphql::escape_graphql_string;
use rapidhash::{HashMapExt, RapidHashMap};
use serde::{Deserialize, Serialize};

/// Lean `Goals.maxInfrastructureRetries`: the limit of a Goal whose Task
/// declares no `goal_max_infrastructure_retries`.
pub const MAX_INFRASTRUCTURE_RETRIES: i64 = 2;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GoalDocument {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub goal_id: String,
    pub session_id: String,
    pub node_did: String,
    #[serde(default)]
    pub objective: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub token_budget: Option<i64>,
    #[serde(default)]
    pub assignment_root_request_doc_id: Option<String>,
    #[serde(default)]
    pub tokens_used: Option<i64>,
    #[serde(default)]
    pub token_usage_baseline: Option<i64>,
    #[serde(default)]
    pub active_time_seconds: Option<i64>,
    #[serde(default)]
    pub active_started_at: Option<String>,
    #[serde(default)]
    pub blocked_reason: Option<String>,
    #[serde(default)]
    pub last_continued_from_request_id: Option<String>,
    #[serde(default)]
    pub continuation_sequence: Option<i64>,
    #[serde(default)]
    pub wrapup_requested: Option<bool>,
    #[serde(default)]
    pub wrapup_completed: Option<bool>,
    #[serde(default)]
    pub infrastructure_retry_count: Option<i64>,
    #[serde(default)]
    pub max_infrastructure_retries: Option<i64>,
    #[serde(default)]
    pub last_failure: Option<String>,
    #[serde(default)]
    pub completion_evidence: Option<String>,
    #[serde(default)]
    pub auto_resume_at_reset: Option<bool>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Lean `GoalProgress.Record` as JSON: the no-progress streak and the
    /// latest goal turn's call prints.
    #[serde(default)]
    pub progress_record: Option<String>,
}

impl GoalDocument {
    pub fn parsed_status(&self) -> Option<GoalStatus> {
        GoalStatus::parse(&self.status)
    }

    pub fn current_active_time_seconds(&self, now: DateTime<Utc>) -> i64 {
        let persisted = self.active_time_seconds.unwrap_or_default().max(0);
        if self.parsed_status() != Some(GoalStatus::Active) {
            return persisted;
        }
        let elapsed = self
            .active_started_at
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|started| (now - started.with_timezone(&Utc)).num_seconds().max(0))
            .unwrap_or_default();
        persisted.saturating_add(elapsed)
    }

    pub fn continuation_sequence(&self) -> i64 {
        self.continuation_sequence.unwrap_or_default().max(0)
    }

    /// The limit pinned when the Goal was assigned, or the default.
    pub fn max_infrastructure_retries(&self) -> i64 {
        self.max_infrastructure_retries
            .unwrap_or(MAX_INFRASTRUCTURE_RETRIES)
    }

    /// The limits as stored: unset stays unset, as on the creation claim.
    pub fn pinned_limits(&self) -> GoalLimits {
        GoalLimits {
            max_infrastructure_retries: self.max_infrastructure_retries,
        }
    }
}

pub fn snapshot(goal: &GoalDocument, now: DateTime<Utc>) -> GoalSnapshot {
    GoalSnapshot {
        goal_id: goal.goal_id.clone(),
        session_id: goal.session_id.clone(),
        node_did: goal.node_did.clone(),
        objective: goal.objective.clone(),
        status: goal.status.clone(),
        token_budget: goal.token_budget,
        tokens_used: goal.tokens_used.unwrap_or_default().max(0),
        active_time_seconds: goal.current_active_time_seconds(now),
        max_infrastructure_retries: goal.max_infrastructure_retries(),
        continuation_sequence: goal.continuation_sequence(),
        wrapup_requested: goal.wrapup_requested.unwrap_or(false),
        wrapup_completed: goal.wrapup_completed.unwrap_or(false),
        blocked_reason: goal.blocked_reason.clone(),
        last_failure: goal.last_failure.clone(),
        completion_evidence: goal.completion_evidence.clone(),
        created_at: goal.created_at.clone(),
        updated_at: goal.updated_at.clone(),
    }
}

#[derive(Debug, Deserialize)]
struct GoalDocumentRef {
    #[serde(rename = "_docID")]
    doc_id: String,
}

#[derive(Debug, Deserialize)]
pub struct GoalCompositeCommit {
    #[serde(default)]
    pub cid: String,
    #[serde(default)]
    pub height: i64,
    #[serde(default, rename = "fieldName")]
    pub field_name: String,
    #[serde(default)]
    pub heads: Vec<GoalCommitHead>,
    #[serde(default)]
    pub links: Option<Vec<GoalCommitHead>>,
}

#[derive(Debug, Deserialize)]
pub struct GoalCommitHead {
    #[serde(default)]
    pub cid: String,
    #[serde(default, rename = "fieldName")]
    pub field_name: String,
    #[serde(default)]
    pub height: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReuseFacts {
    pub parent_count: usize,
    pub metadata_complete: bool,
    pub assignment_written: bool,
}

impl ReuseFacts {
    pub fn can_reuse(&self) -> bool {
        self.parent_count == 1 && self.metadata_complete && !self.assignment_written
    }
}

impl GoalCompositeCommit {
    pub fn reuse_facts(&self) -> ReuseFacts {
        let complete = |link: &GoalCommitHead| {
            !link.cid.is_empty() && link.height.is_some_and(|height| height >= 0)
        };
        ReuseFacts {
            parent_count: self.heads.len(),
            metadata_complete: self.heads.iter().all(|head| {
                complete(head)
                    && head.field_name == "_C"
                    && head.height.is_some_and(|height| height < self.height)
            }) && self.links.as_ref().is_some_and(|links| {
                links.iter().all(|link| {
                    complete(link)
                        && GOAL_FIELDS
                            .split_whitespace()
                            .any(|field| field == link.field_name)
                })
            }),
            assignment_written: self.links.as_ref().is_some_and(|links| {
                links.iter().any(|link| {
                    matches!(
                        link.field_name.as_str(),
                        "_docID"
                            | "goal_id"
                            | "node_did"
                            | "session_id"
                            | "assignment_root_request_doc_id"
                            | "status"
                    )
                })
            }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct GoalVersion {
    pub goal: GoalDocument,
    pub commit_cid: String,
    pub height: i64,
    pub parent_commit_cids: Vec<String>,
}

pub async fn load_goal_doc_ids_for_session(
    access: &impl ConfigRead,
    node_did: &str,
    session_id: &str,
) -> Result<Vec<String>> {
    let escaped_owner = escape_graphql_string(node_did);
    let escaped_session_id = escape_graphql_string(session_id);
    let query = format!(
        r#"{{
            Goal(
                filter: {{ node_did: {{ _eq: "{escaped_owner}" }}, filed_under: {{ node_did: {{ _eq: "{escaped_owner}" }}, session_id: {{ _eq: "{escaped_session_id}" }} }}, session_id: {{ _eq: "{escaped_session_id}" }} }},
                showDeleted: true
            ) {{ _docID }}
        }}"#
    );
    let response = access.execute_read(&query).await?;
    let docs: Vec<GoalDocumentRef> = serde_json::from_value(
        response
            .pointer("/data/Goal")
            .cloned()
            .context("Goal history query omitted its rows")?,
    )?;
    Ok(docs.into_iter().map(|doc| doc.doc_id).collect())
}

pub async fn load_goal_composite_commits(
    access: &impl ConfigRead,
    doc_id: &str,
) -> Result<Vec<GoalCompositeCommit>> {
    // Do not send a fieldName filter: DefraDB evaluates that filter in memory
    // and currently degrades malformed filters to no filter.
    let escaped_doc_id = escape_graphql_string(doc_id);
    let response = access
        .execute_read(&format!(
            r#"query {{
                _commits(docID: "{escaped_doc_id}") {{
                    cid
                    height
                    fieldName
                    heads {{ cid height fieldName }}
                    links {{ cid height fieldName }}
                }}
            }}"#
        ))
        .await
        .with_context(|| format!("reading native Goal history for {doc_id}"))?;
    let commit_values = response
        .pointer("/data/_commits")
        .and_then(serde_json::Value::as_array)
        .context("Goal _commits response carried no data._commits array")?;
    let mut commits = commit_values
        .iter()
        .cloned()
        .map(serde_json::from_value::<GoalCompositeCommit>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("decoding Goal composite commits")?
        .into_iter()
        .filter(|commit| commit.field_name == "_C" && !commit.cid.trim().is_empty())
        .collect::<Vec<_>>();
    commits.sort_by(|left, right| (left.height, &left.cid).cmp(&(right.height, &right.cid)));
    commits.dedup_by(|left, right| left.cid == right.cid);
    if commits.is_empty() {
        anyhow::bail!("Goal {doc_id} is visible but its native composite history is unavailable");
    }

    let known_cids = commits
        .iter()
        .map(|commit| commit.cid.as_str())
        .collect::<BTreeSet<_>>();
    for commit in &commits {
        for parent in commit.heads.iter().filter(|head| head.field_name == "_C") {
            if !known_cids.contains(parent.cid.as_str()) {
                anyhow::bail!(
                    "Goal {doc_id} history is incomplete: composite {} references unavailable parent {}",
                    commit.cid,
                    parent.cid
                );
            }
        }
    }
    Ok(commits)
}

pub async fn load_goal_snapshots(
    access: &impl ConfigRead,
    expected_node_did: &str,
    expected_session_id: &str,
    doc_id: &str,
    commits: &[&GoalCompositeCommit],
) -> Result<RapidHashMap<String, GoalDocument>> {
    let escaped_doc_id = escape_graphql_string(doc_id);
    let mut snapshots = RapidHashMap::new();
    for (batch_index, batch) in commits.chunks(32).enumerate() {
        let cid_list = batch
            .iter()
            .map(|commit| format!(r#""{}""#, escape_graphql_string(&commit.cid)))
            .collect::<Vec<_>>()
            .join(", ");
        let response = access.execute_read(&format!(r#"query {{
            Goal(cid: [{cid_list}], docID: "{escaped_doc_id}", showDeleted: true) {{ {GOAL_FIELDS} }}
        }}"#)).await.with_context(|| format!(
            "reconstructing native Goal versions for {doc_id}, batch {} ({} commits)",
            batch_index + 1, batch.len()))?;
        let rows: Vec<GoalDocument> = serde_json::from_value(
            response
                .pointer("/data/Goal")
                .cloned()
                .context("Goal version query omitted its rows")?,
        )
        .context("decoding historical Goal versions")?;
        anyhow::ensure!(
            rows.len() == batch.len(),
            "Goal {doc_id} history batch {} returned {} snapshots for {} visible commits",
            batch_index + 1,
            rows.len(),
            batch.len()
        );
        for (commit, snapshot) in batch.iter().zip(rows) {
            anyhow::ensure!(
                snapshot.doc_id == doc_id,
                "Goal commit {} reconstructed document {}, expected {}",
                commit.cid,
                snapshot.doc_id,
                doc_id
            );
            anyhow::ensure!(
                snapshot.node_did == expected_node_did,
                "Goal commit {} belongs to a different owner",
                commit.cid
            );
            anyhow::ensure!(
                snapshot.session_id == expected_session_id,
                "Goal commit {} reconstructed session {}, expected {}",
                commit.cid,
                snapshot.session_id,
                expected_session_id
            );
            anyhow::ensure!(
                !snapshot.goal_id.trim().is_empty()
                    && !snapshot.node_did.trim().is_empty()
                    && !snapshot.status.trim().is_empty(),
                "Goal commit {} reconstructed without complete goal, agent, and status identity",
                commit.cid
            );
            snapshots.insert(commit.cid.clone(), snapshot);
        }
    }
    Ok(snapshots)
}

pub async fn load_goal_versions_for_session(
    access: &impl ConfigRead,
    node_did: &str,
    session_id: &str,
) -> Result<Vec<GoalVersion>> {
    let doc_ids = load_goal_doc_ids_for_session(access, node_did, session_id).await?;
    let mut versions = Vec::new();
    for doc_id in doc_ids {
        let commits = load_goal_composite_commits(access, &doc_id).await?;
        let required = commits.iter().collect::<Vec<_>>();
        let mut snapshots =
            load_goal_snapshots(access, node_did, session_id, &doc_id, &required).await?;
        for commit in commits {
            let parents = commit
                .heads
                .iter()
                .filter(|head| head.field_name == "_C")
                .map(|head| head.cid.clone())
                .collect::<Vec<_>>();
            let goal = snapshots
                .remove(&commit.cid)
                .context("Goal history revision has no native snapshot")?;
            versions.push(GoalVersion {
                goal,
                commit_cid: commit.cid,
                height: commit.height,
                parent_commit_cids: parents,
            });
        }
    }
    Ok(versions)
}

#[cfg(test)]
mod pushdown_tests;
