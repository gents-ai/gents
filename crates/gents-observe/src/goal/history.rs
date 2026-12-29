use anyhow::{Context, Result};
use gents_protocol::session::FILED_UNDER_ID;
use gents_session::goal_history::{
    load_goal_composite_commits, load_goal_doc_ids_for_session, load_goal_snapshots, GoalDocument,
};
#[cfg(test)]
use gents_session::goal_history::{load_goal_versions_for_session, ReuseFacts};
use gents_store::config_client::ConfigRead;

use super::GOAL_FIELDS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoalVersionIdentity {
    pub(crate) doc_id: String,
    pub(crate) goal_id: String,
    pub(crate) node_did: String,
    pub(crate) session_id: String,
    pub(crate) assignment_root_request_doc_id: Option<String>,
    pub(crate) status: String,
}

impl From<&GoalDocument> for GoalVersionIdentity {
    fn from(goal: &GoalDocument) -> Self {
        Self {
            doc_id: goal.doc_id.clone(),
            goal_id: goal.goal_id.clone(),
            node_did: goal.node_did.clone(),
            session_id: goal.session_id.clone(),
            assignment_root_request_doc_id: goal.assignment_root_request_doc_id.clone(),
            status: goal.status.clone(),
        }
    }
}

/// Every native revision retains its assignment projection and causal edges.
/// Full payloads are available only where reconstructed, including every
/// assignment frontier. An inherited projection is never a display snapshot.
#[derive(Debug, Clone)]
pub(crate) struct GoalAssignmentVersion {
    pub(crate) identity: GoalVersionIdentity,
    pub(crate) snapshot: Option<GoalDocument>,
    pub(crate) commit_cid: String,
    pub(crate) height: i64,
    pub(crate) parent_commit_cids: Vec<String>,
}

impl GoalAssignmentVersion {
    pub(crate) fn from_snapshot(
        goal: GoalDocument,
        commit_cid: String,
        height: i64,
        parent_commit_cids: Vec<String>,
    ) -> Self {
        Self {
            identity: GoalVersionIdentity::from(&goal),
            snapshot: Some(goal),
            commit_cid,
            height,
            parent_commit_cids,
        }
    }
}

/// The Goal fields that identify an assignment, which a revision must not
/// write to carry its parent's projection.
const ASSIGNMENT_IDENTITY_FIELDS: &str =
    "goal_id node_did session_id assignment_root_request_doc_id status";

/// The declared read of a session's Goal history at `request.queue.scope`:
/// every native revision of the session's Goals, deleted ones included,
/// projected on assignment identity.
pub(crate) fn assignment_history_read(
    node_did: &str,
    session_id: &str,
) -> gents_session::request::hooks::hook::Query {
    gents_session::request::hooks::hook::Query::select(
        "Goal",
        format!("{ASSIGNMENT_IDENTITY_FIELDS} {FILED_UNDER_ID}"),
    )
    .eq("node_did", node_did)
    .eq("session_id", session_id)
    .revisions(GOAL_FIELDS)
}

/// The assignment versions the rows of `assignment_history_read` show. A
/// version's snapshot holds its assignment identity only.
pub(crate) fn assignment_versions_from_rows<'a>(
    expected_node_did: &str,
    expected_session_id: &str,
    rows: impl IntoIterator<Item = &'a gents_session::request::hooks::effect::Row>,
) -> Result<Vec<GoalAssignmentVersion>> {
    let mut versions = Vec::new();
    for row in rows {
        let revision = row
            .value
            .get("_revision")
            .context("Goal history row carries no native revision")?;
        let cid = revision
            .get("cid")
            .and_then(serde_json::Value::as_str)
            .context("Goal history row carries no commit")?
            .to_owned();
        let height = revision
            .get("height")
            .and_then(serde_json::Value::as_i64)
            .context("Goal history row carries no height")?;
        let parents: Vec<String> = serde_json::from_value(
            revision
                .get("parents")
                .cloned()
                .context("Goal history row carries no parents")?,
        )?;
        let inherited = revision
            .get("inherited")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let snapshot: GoalDocument = serde_json::from_value(row.value.clone())
            .context("decoding historical Goal versions")?;
        if !inherited {
            anyhow::ensure!(
                snapshot.node_did == expected_node_did,
                "Goal commit {} belongs to a different owner",
                cid
            );
            anyhow::ensure!(
                snapshot.session_id == expected_session_id,
                "Goal commit {} reconstructed session {}, expected {}",
                cid,
                snapshot.session_id,
                expected_session_id
            );
            anyhow::ensure!(
                !snapshot.goal_id.trim().is_empty()
                    && !snapshot.node_did.trim().is_empty()
                    && !snapshot.status.trim().is_empty(),
                "Goal commit {} reconstructed without complete goal, agent, and status identity",
                cid
            );
        }
        versions.push(GoalAssignmentVersion::from_snapshot(
            snapshot, cid, height, parents,
        ));
    }
    Ok(versions)
}

pub(crate) async fn load_assignment_versions_for_session(
    access: &impl ConfigRead,
    node_did: &str,
    session_id: &str,
) -> Result<Vec<GoalAssignmentVersion>> {
    let doc_ids = load_goal_doc_ids_for_session(access, node_did, session_id).await?;
    let mut versions = Vec::new();
    for doc_id in doc_ids {
        versions.extend(
            load_goal_document_assignment_versions(access, node_did, session_id, &doc_id).await?,
        );
    }
    Ok(versions)
}

async fn load_goal_document_assignment_versions(
    access: &impl ConfigRead,
    expected_node_did: &str,
    expected_session_id: &str,
    doc_id: &str,
) -> Result<Vec<GoalAssignmentVersion>> {
    use rapidhash::{HashMapExt, RapidHashMap};
    let commits = load_goal_composite_commits(access, doc_id).await?;
    let required = commits
        .iter()
        .filter(|commit| !commit.reuse_facts().can_reuse())
        .collect::<Vec<_>>();
    let mut snapshots = load_goal_snapshots(
        access,
        expected_node_did,
        expected_session_id,
        doc_id,
        &required,
    )
    .await?;
    let mut versions: Vec<GoalAssignmentVersion> = Vec::with_capacity(commits.len());
    let mut positions = RapidHashMap::new();
    for commit in &commits {
        let parents = commit
            .heads
            .iter()
            .filter(|head| head.field_name == "_C")
            .map(|head| head.cid.clone())
            .collect::<Vec<_>>();
        let version = if let Some(snapshot) = snapshots.remove(&commit.cid) {
            GoalAssignmentVersion::from_snapshot(
                snapshot,
                commit.cid.clone(),
                commit.height,
                parents,
            )
        } else {
            anyhow::ensure!(
                commit.reuse_facts().can_reuse(),
                "Goal revision has no native reconstruction"
            );
            let head = &commit.heads[0];
            let parent: &GoalAssignmentVersion = &versions[*positions
                .get(head.cid.as_str())
                .context("Goal history parent is unavailable before projection")?];
            anyhow::ensure!(
                Some(parent.height) == head.height,
                "Goal history parent metadata disagrees with its native revision"
            );
            GoalAssignmentVersion {
                identity: parent.identity.clone(),
                snapshot: None,
                commit_cid: commit.cid.clone(),
                height: commit.height,
                parent_commit_cids: parents,
            }
        };
        positions.insert(commit.cid.as_str(), versions.len());
        versions.push(version);
    }
    let frontier = super::request_assignment::latest_assignment_versions(&versions)?;
    let missing = frontier
        .into_iter()
        .filter(|version| version.snapshot.is_none())
        .map(|version| &commits[positions[version.commit_cid.as_str()]])
        .collect::<Vec<_>>();
    let complete = load_goal_snapshots(
        access,
        expected_node_did,
        expected_session_id,
        doc_id,
        &missing,
    )
    .await?;
    for (cid, snapshot) in complete {
        let version = &mut versions[positions[cid.as_str()]];
        anyhow::ensure!(
            version.identity == GoalVersionIdentity::from(&snapshot),
            "Goal assignment projection disagrees with its native frontier"
        );
        version.snapshot = Some(snapshot);
    }
    Ok(versions)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod native_projection_tests;
