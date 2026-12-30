use std::path::Path;
use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;
use serde_json::Value;

use super::spill::{SpillHandle, SpillWriter};
use crate::config_client::ConfigAccess;
use crate::graphql::{composite_commits_at, escape_graphql_string};
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::{Result, StoreMigrationError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFileVersion {
    pub old_cid: String,
    pub spill: SpillHandle,
}

pub(crate) async fn check_unsettled_ephemeral(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    source_data: &Path,
    collection: Collection,
    cv: &schema::CollectionVersion,
) -> Result<usize> {
    let desired_fields: &[&str] = match collection {
        Collection::AgentToolControlClaim => &["settled"],
        Collection::ClientAuthoredSubmission => &["pending", "withdrawn"],
        _ => &[],
    };
    let mut selection = String::from("_docID");
    for &field in desired_fields {
        if cv.fields.iter().any(|f| f.name == field) {
            selection.push(' ');
            selection.push_str(field);
        }
    }
    let query = format!("{{ {} {{ {selection} }} }}", cv.name);
    let response = ConfigAccess::read_local_as_nac_owner(
        node,
        nac_owner,
        &query,
        "store_migration.check_ephemeral",
    )
    .await
    .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, &cv.name);
    let unsettled = match collection {
        Collection::AgentToolControlClaim => rows
            .iter()
            .filter(|row| row.get("settled").and_then(Value::as_bool) != Some(true))
            .count(),
        Collection::GoalCreationClaim
        | Collection::AgentRequestBackendWait
        | Collection::PendingChatSubmission => rows.len(),
        Collection::ClientAuthoredSubmission => rows
            .iter()
            .filter(|row| {
                row.get("pending").and_then(Value::as_bool) == Some(true)
                    && row.get("withdrawn").is_none_or(Value::is_null)
            })
            .count(),
        _ => 0,
    };
    if unsettled > 0 {
        return Err(StoreMigrationError::UnsettledEphemeralWork {
            data: source_data.to_path_buf(),
            collection: cv.name.clone(),
            count: unsettled,
        });
    }
    Ok(rows.len())
}

pub(crate) async fn export_tool_file_versions(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    collection_name: &str,
    doc_id: &str,
    col_idx: u32,
    spill: &Mutex<SpillWriter>,
) -> Result<Vec<ToolFileVersion>> {
    let query = format!(
        r#"query {{ _commits(docID: "{}") {{ cid height fieldName }} }}"#,
        escape_graphql_string(doc_id)
    );
    let response = ConfigAccess::read_local_as_nac_owner(
        node,
        nac_owner,
        &query,
        "store_migration.export_file_commits",
    )
    .await
    .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
    let mut commits = composite_commits_at(
        response.get("data").and_then(|d| d.get("_commits")),
        "_commits",
    )
    .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
    commits.sort_by(|a, b| a.height.cmp(&b.height).then_with(|| a.cid.cmp(&b.cid)));

    let mut versions = Vec::with_capacity(commits.len());
    for commit in commits {
        let ver_query = format!(
            r#"{{ {collection_name}(cid: ["{}"]) {{ _docID text blob }} }}"#,
            escape_graphql_string(&commit.cid)
        );
        let ver_resp = ConfigAccess::read_local_as_nac_owner(
            node,
            nac_owner,
            &ver_query,
            "store_migration.export_file_version",
        )
        .await
        .map_err(|error| StoreMigrationError::Export(error.to_string()))?;
        let rows = gents_protocol::graphql::graphql_rows_from_response(&ver_resp, collection_name);
        if rows.len() != 1 {
            return Err(StoreMigrationError::Export(format!(
                "ToolFileContent {doc_id} historical cid {} returned {} rows (expected 1)",
                commit.cid,
                rows.len()
            )));
        }
        let row = &rows[0];
        let text = row.get("text").and_then(Value::as_str).map(str::to_owned);
        let blob = row.get("blob").and_then(Value::as_str).map(str::to_owned);
        let handle = spill
            .lock()
            .map_err(|_| StoreMigrationError::Export("spill writer mutex poisoned".to_owned()))?
            .append_tool_file_version(col_idx, text, blob)?;
        versions.push(ToolFileVersion {
            old_cid: commit.cid,
            spill: handle,
        });
    }
    Ok(versions)
}
