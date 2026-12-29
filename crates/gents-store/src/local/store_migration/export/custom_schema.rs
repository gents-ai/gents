use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use schema::{CType, CollectionVersion, FieldKind, ScalarArrayKind, ScalarKind};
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

pub(crate) fn collection_version_to_sdl(
    cv: &CollectionVersion,
    source_policy_ids: &BTreeMap<String, String>,
    target_ids: &HomePolicyIds,
    custom_policy_ids: &BTreeMap<String, String>,
) -> Result<String> {
    if cv.query.is_some() {
        return Err(StoreMigrationError::CustomCollection {
            collection: cv.name.clone(),
            reason: "custom schema views are not supported by staged migration".to_owned(),
        });
    }
    let mut header = format!("type {}", cv.name);
    if let Some(policy) = cv.policy.as_ref() {
        let mapped_id = remap_policy_id(
            &cv.name,
            &policy.id,
            source_policy_ids,
            target_ids,
            custom_policy_ids,
        )?;
        header.push_str(&format!(
            " @policy(id: \"{}\", resource: \"{}\")",
            escape_graphql_string(&mapped_id),
            escape_graphql_string(&policy.resource_name)
        ));
    }
    if cv.is_branchable {
        header.push_str(" @branchable");
    }
    for index in &cv.indexes {
        if index.auto_generated || index.fields.is_empty() {
            continue;
        }
        let fields = index
            .fields
            .iter()
            .map(|f| format!("\"{}\"", escape_graphql_string(&f.name)))
            .collect::<Vec<_>>()
            .join(", ");
        if index.unique {
            header.push_str(&format!(" @index(fields: [{fields}], unique: true)"));
        } else {
            header.push_str(&format!(" @index(fields: [{fields}])"));
        }
    }
    header.push_str(" {\n");
    for field in &cv.fields {
        if field.name == "_docID" || field.name == "_version" {
            continue;
        }
        let Some(gql_type) = render_field_kind(&cv.name, &field.name, &field.kind)? else {
            continue;
        };
        header.push_str(&format!("    {}: {gql_type}", field.name));
        if field.immutable {
            header.push_str(" @immutable");
        }
        match &field.crdt_type {
            CType::None | CType::LwwRegister | CType::Object | CType::Composite => {}
            CType::PnCounter => header.push_str(" @crdt(type: pncounter)"),
            CType::PCounter => header.push_str(" @crdt(type: pcounter)"),
            CType::Text => header.push_str(" @crdt(type: text)"),
            CType::Json => header.push_str(" @crdt(type: json)"),
            CType::Custom(name) => {
                header.push_str(&format!(" @crdt(type: {})", name.as_str()));
            }
            other => {
                return Err(StoreMigrationError::CustomCollection {
                    collection: cv.name.clone(),
                    reason: format!("unsupported CRDT type {other:?} on field {}", field.name),
                });
            }
        }
        header.push('\n');
    }
    header.push('}');
    Ok(header)
}

fn remap_policy_id(
    collection: &str,
    source_id: &str,
    source_policy_ids: &BTreeMap<String, String>,
    target_ids: &HomePolicyIds,
    custom_policy_ids: &BTreeMap<String, String>,
) -> Result<String> {
    for (key, builtin) in [
        ("household", BuiltInPolicy::Household),
        ("client_journal", BuiltInPolicy::ClientJournal),
        ("tool_file_change", BuiltInPolicy::ToolFileChange),
    ] {
        let target_id = target_ids.id(builtin);
        if source_id == target_id
            || source_policy_ids
                .get(key)
                .is_some_and(|known| known == source_id)
        {
            return Ok(target_id.to_owned());
        }
    }
    if let Some(mapped) = custom_policy_ids.get(source_id) {
        return Ok(mapped.clone());
    }
    Err(StoreMigrationError::CustomCollection {
        collection: collection.to_owned(),
        reason: format!("policy id {source_id} does not map to a target built-in or custom policy"),
    })
}

fn render_field_kind(collection: &str, field: &str, kind: &FieldKind) -> Result<Option<String>> {
    let rendered = match kind {
        FieldKind::Scalar(ScalarKind::None) => return Ok(None),
        FieldKind::Scalar(scalar) => {
            render_scalar(*scalar).ok_or_else(|| StoreMigrationError::CustomCollection {
                collection: collection.to_owned(),
                reason: format!("unsupported scalar field {field} ({scalar:?})"),
            })?
        }
        FieldKind::ScalarArray(arr) => render_scalar_array(*arr),
        other => {
            return Err(StoreMigrationError::CustomCollection {
                collection: collection.to_owned(),
                reason: format!("unsupported non-scalar field {field} ({other:?})"),
            });
        }
    };
    Ok(Some(rendered))
}

fn render_scalar(kind: ScalarKind) -> Option<String> {
    let s = match kind {
        ScalarKind::NillableBool => "Boolean",
        ScalarKind::NillableInt => "Int",
        ScalarKind::NillableFloat64 => "Float64",
        ScalarKind::NillableFloat32 => "Float32",
        ScalarKind::NillableDateTime => "DateTime",
        ScalarKind::NillableString => "String",
        ScalarKind::NillableBlob => "Blob",
        ScalarKind::NillableJson => "JSON",
        ScalarKind::Bool => "Boolean!",
        ScalarKind::Int => "Int!",
        ScalarKind::Float64 => "Float64!",
        ScalarKind::Float32 => "Float32!",
        ScalarKind::String => "String!",
        ScalarKind::DateTime => "DateTime!",
        ScalarKind::Blob => "Blob!",
        ScalarKind::Json => "JSON!",
        _ => return None,
    };
    Some(s.to_owned())
}

fn render_scalar_array(kind: ScalarArrayKind) -> String {
    let inner = match kind.element_kind() {
        ScalarKind::Bool => "Boolean",
        ScalarKind::Int => "Int",
        ScalarKind::Float64 => "Float64",
        ScalarKind::Float32 => "Float32",
        ScalarKind::DateTime => "DateTime",
        _ => "String",
    };
    if kind.has_nillable_elements() {
        format!("[{inner}]")
    } else {
        format!("[{inner}!]")
    }
}

pub(crate) async fn check_unsettled_ephemeral(
    node: &Arc<EmbeddedNode>,
    nac_owner: &identity::Did,
    source_data: &Path,
    collection: Collection,
    cv: &CollectionVersion,
) -> Result<usize> {
    let extra_fields = match collection {
        Collection::AgentToolControlClaim => " settled",
        Collection::ClientAuthoredSubmission => " pending withdrawn",
        _ => "",
    };
    let query = format!("{{ {} {{ _docID{extra_fields} }} }}", cv.name);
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
    spill: &mut SpillWriter,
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
        if let Some(row) = rows.first() {
            let text = row.get("text").and_then(Value::as_str).map(str::to_owned);
            let blob = row.get("blob").and_then(Value::as_str).map(str::to_owned);
            let handle = spill.append_tool_file_version(text, blob)?;
            versions.push(ToolFileVersion {
                old_cid: commit.cid,
                spill: handle,
            });
        }
    }
    Ok(versions)
}
