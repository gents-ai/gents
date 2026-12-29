use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_store::config_client::ConfigAccess;
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaInputKind {
    Sdl,
    Patch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaInput {
    path: PathBuf,
    kind: SchemaInputKind,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchemaApplyFileResult {
    pub(super) path: String,
    pub(super) status: &'static str,
    pub(super) collections: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchemaApplyPatchResult {
    path: String,
    status: &'static str,
    collection: String,
    applied_fields: Vec<String>,
    skipped_fields: Vec<String>,
    version_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisteredPolicy {
    pub pack: String,
    pub name: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackSchemaPhase {
    pub status: &'static str,
    pub root: String,
    pub schema_files: Vec<SchemaApplyFileResult>,
    pub patch_files: Vec<SchemaApplyPatchResult>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub registered_policies: Vec<RegisteredPolicy>,
}

impl PackSchemaPhase {
    pub fn changed(&self) -> bool {
        self.schema_files
            .iter()
            .any(|file| file.status != "already_exists")
            || self
                .patch_files
                .iter()
                .any(|patch| patch.status != "already_exists")
    }
}

pub async fn apply_pack_schemas_if_present(
    access: &ConfigAccess,
    pack_root: &Path,
) -> Result<Option<PackSchemaPhase>> {
    let schemas_dir = pack_root.join("schemas");
    if !schemas_dir.is_dir() {
        return Ok(None);
    }
    let inputs = discover_schema_inputs(&schemas_dir, &[])?;
    if inputs.is_empty() {
        anyhow::bail!(
            "pack root {} has a schemas/ directory but no *.graphql, *.gql, *.patch.json, or *.json-patch files",
            pack_root.display()
        );
    }
    let policies = discover_pack_policies(access, pack_root).await?;
    Ok(Some(
        apply_schema_inputs_with_policies(access, &schemas_dir, &inputs, &policies).await?,
    ))
}

async fn discover_pack_policies(
    access: &ConfigAccess,
    pack_root: &Path,
) -> Result<crate::pack::collection_policy::DeclaredPackPolicies> {
    let policies_dir = pack_root.join("policies");
    if !policies_dir.is_dir() {
        return Ok(crate::pack::collection_policy::DeclaredPackPolicies::default());
    }
    let mut entries = fs::read_dir(&policies_dir)
        .with_context(|| format!("reading policy directory {}", policies_dir.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| {
            format!(
                "reading policy directory entries from {}",
                policies_dir.display()
            )
        })?;
    entries.sort_by_key(|entry| entry.path());
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("reading pack policy {}", path.display()))?;
            files.push((path.display().to_string(), raw));
        }
    }
    crate::pack::collection_policy::DeclaredPackPolicies::parse_for_access(
        access,
        None,
        &pack_root.display().to_string(),
        &files,
    )
    .await
}

pub async fn apply_schema_inputs(
    access: &ConfigAccess,
    root: &Path,
    inputs: &[SchemaInput],
) -> Result<PackSchemaPhase> {
    let policies = crate::pack::collection_policy::DeclaredPackPolicies::default();
    apply_schema_inputs_with_policies(access, root, inputs, &policies).await
}

async fn apply_schema_inputs_with_policies(
    access: &ConfigAccess,
    root: &Path,
    inputs: &[SchemaInput],
    policies: &crate::pack::collection_policy::DeclaredPackPolicies,
) -> Result<PackSchemaPhase> {
    let patches = inputs
        .iter()
        .any(|input| input.kind == SchemaInputKind::Patch);

    // Pre-validate all SDL files, policy bindings, and patches before publishing any policy or schema.
    let mut rendered_sdls = Vec::new();
    let mut referenced_policies = BTreeSet::new();
    let mut planned_digests = BTreeMap::<String, String>::new();
    let pack_label = root.display().to_string();
    for input in inputs
        .iter()
        .filter(|input| input.kind == SchemaInputKind::Sdl)
    {
        let raw_sdl = fs::read_to_string(&input.path)
            .with_context(|| format!("reading schema SDL {}", input.path.display()))?;
        let validated = policies.validate_and_render_parsed(&pack_label, &raw_sdl)?;
        referenced_policies.extend(validated.referenced_policies);
        let sdl = validated.sdl;
        for collection in &validated.parsed {
            if gents_store::schema::catalog::is_runtime_collection(&collection.name) {
                return Err(
                    crate::pack::collection_ownership::CollectionOwnershipError::RuntimeCollision {
                        pack: pack_label.clone(),
                        collection: collection.name.clone(),
                    }
                    .into(),
                );
            }
            let digest = gents_store::config_client::collection_schema_contract_digest(
                &serde_json::to_value(collection)?,
            )?;
            if let Some(previous) = planned_digests.insert(collection.name.clone(), digest.clone())
            {
                if previous != digest {
                    return Err(
                        crate::pack::collection_ownership::CollectionOwnershipError::SchemaConflict {
                            pack: pack_label.clone(),
                            collection: collection.name.clone(),
                            existing_owner: "another schema file in this pack".to_owned(),
                            detail: "declared schema contract differs".to_owned(),
                        }
                        .into(),
                    );
                }
            }
        }
        rendered_sdls.push((input.path.clone(), sdl));
    }
    for input in inputs
        .iter()
        .filter(|input| input.kind == SchemaInputKind::Patch)
    {
        let raw = fs::read_to_string(&input.path)
            .with_context(|| format!("reading schema patch {}", input.path.display()))?;
        let path_label = input.path.display().to_string();
        parse_and_validate_patch_targets(&pack_label, &path_label, &raw)?;
    }

    // Preview every schema using predicted deterministic policy IDs BEFORE registering
    // any policy, so a schema conflict never leaves orphan policies behind.
    let mut sdl_plans = Vec::new();
    for (path, sdl) in rendered_sdls {
        let plan = gents_store::config_client::preview_client_schema_install(access, &sdl, patches)
            .await
            .with_context(|| format!("preview schema SDL {}", path.display()))?;
        sdl_plans.push((path, sdl, plan));
    }

    let registered_policies = if !referenced_policies.is_empty() {
        policies
            .register(access, &pack_label, Some(&referenced_policies))
            .await?
            .into_iter()
            .map(|(name, id)| RegisteredPolicy {
                pack: pack_label.clone(),
                name,
                id,
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut schema_files = Vec::new();
    let mut published_collections = Vec::new();
    for (path, sdl, plan) in &sdl_plans {
        let receipt = match gents_store::config_client::apply_client_schema_install(
            access,
            sdl,
            &plan.artifact_digest,
            patches,
        )
        .await
        .with_context(|| format!("publish schema SDL {}", path.display()))
        {
            Ok(receipt) => receipt,
            Err(error) => {
                let _ = crate::pack::collection_ownership::rollback_published_collections(
                    access,
                    &published_collections,
                )
                .await;
                return Err(error);
            }
        };
        let collections: Vec<String> = receipt.collection_contracts.into_keys().collect();
        if receipt.requires_publication {
            published_collections.extend(collections.iter().cloned());
        }
        schema_files.push(SchemaApplyFileResult {
            path: path.display().to_string(),
            status: if receipt.requires_publication {
                "applied"
            } else {
                "already_exists"
            },
            collections,
        });
    }

    let mut patch_files = Vec::new();
    for input in inputs
        .iter()
        .filter(|input| input.kind == SchemaInputKind::Patch)
    {
        match apply_patch_file(access, &input.path).await {
            Ok(patch) => patch_files.push(patch),
            Err(error) => {
                let _ = crate::pack::collection_ownership::rollback_published_collections(
                    access,
                    &published_collections,
                )
                .await;
                return Err(error);
            }
        }
    }

    for (path, sdl, _) in &sdl_plans {
        let check = gents_store::config_client::preview_client_schema_install(access, sdl, patches)
            .await
            .map_err(anyhow::Error::from)
            .and_then(|plan| {
                plan.require_satisfied()
                    .with_context(|| format!("schema series did not satisfy {}", path.display()))
            });
        if let Err(error) = check {
            let _ = crate::pack::collection_ownership::rollback_published_collections(
                access,
                &published_collections,
            )
            .await;
            return Err(error);
        }
    }

    Ok(PackSchemaPhase {
        status: "schema_applied",
        root: root.display().to_string(),
        schema_files,
        patch_files,
        registered_policies,
    })
}

pub fn discover_schema_inputs(
    root: &Path,
    explicit_patches: &[PathBuf],
) -> Result<Vec<SchemaInput>> {
    let mut discovered = Vec::new();
    collect_schema_inputs(root, &mut discovered)?;
    for path in explicit_patches {
        discovered.push(SchemaInput {
            path: path.clone(),
            kind: SchemaInputKind::Patch,
        });
    }

    let mut by_path = BTreeMap::<PathBuf, SchemaInputKind>::new();
    for input in discovered {
        by_path.entry(input.path).or_insert(input.kind);
    }

    Ok(by_path
        .into_iter()
        .map(|(path, kind)| SchemaInput { path, kind })
        .collect())
}

fn collect_schema_inputs(path: &Path, output: &mut Vec<SchemaInput>) -> Result<()> {
    let metadata =
        fs::metadata(path).with_context(|| format!("reading metadata for {}", path.display()))?;
    if metadata.is_file() {
        if let Some(kind) = classify_schema_input(path) {
            output.push(SchemaInput {
                path: path.to_path_buf(),
                kind,
            });
        }
        return Ok(());
    }

    if !metadata.is_dir() {
        anyhow::bail!(
            "schema input path is neither file nor directory: {}",
            path.display()
        );
    }

    let mut entries = fs::read_dir(path)
        .with_context(|| format!("reading schema directory {}", path.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("reading schema directory entries from {}", path.display()))?;
    entries.sort_by_key(|entry| entry.path());

    for entry in entries {
        collect_schema_inputs(&entry.path(), output)?;
    }

    Ok(())
}

fn classify_schema_input(path: &Path) -> Option<SchemaInputKind> {
    let file_name = path.file_name()?.to_string_lossy();
    if file_name.ends_with(".patch.json") || file_name.ends_with(".json-patch") {
        return Some(SchemaInputKind::Patch);
    }

    match path.extension().and_then(|extension| extension.to_str()) {
        Some("graphql" | "gql") => Some(SchemaInputKind::Sdl),
        _ => None,
    }
}

#[cfg(test)]
async fn apply_sdl_file(
    access: &ConfigAccess,
    path: &Path,
    patches: bool,
) -> Result<SchemaApplyFileResult> {
    let sdl = fs::read_to_string(path)
        .with_context(|| format!("reading schema SDL {}", path.display()))?;
    let plan = gents_store::config_client::preview_client_schema_install(access, &sdl, patches)
        .await
        .with_context(|| format!("preview schema SDL {}", path.display()))?;
    let receipt = gents_store::config_client::apply_client_schema_install(
        access,
        &sdl,
        &plan.artifact_digest,
        patches,
    )
    .await
    .with_context(|| format!("publish schema SDL {}", path.display()))?;
    Ok(SchemaApplyFileResult {
        path: path.display().to_string(),
        status: if receipt.requires_publication {
            "applied"
        } else {
            "already_exists"
        },
        collections: receipt.collection_contracts.into_keys().collect(),
    })
}

async fn apply_patch_file(access: &ConfigAccess, path: &Path) -> Result<SchemaApplyPatchResult> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading schema patch {}", path.display()))?;
    apply_patch_raw(access, &path.display().to_string(), &raw).await
}

pub(super) async fn apply_patch_raw(
    access: &ConfigAccess,
    path_label: &str,
    raw: &str,
) -> Result<SchemaApplyPatchResult> {
    let patch = normalize_patch_value(
        serde_json::from_str::<Value>(raw)
            .with_context(|| format!("parsing schema patch JSON {path_label}"))?,
    )?;
    let collection = collection_name_from_patch(&patch)?;
    let field_adds = additive_field_ops(&collection, &patch)?;
    let existing_fields = collection_field_names(access, &collection).await?;

    let (patch_to_apply, applied_fields, skipped_fields) =
        filter_existing_field_adds(&patch, &field_adds, &existing_fields)?;
    if patch_to_apply.as_array().is_some_and(Vec::is_empty) {
        return Ok(SchemaApplyPatchResult {
            path: path_label.to_owned(),
            status: "already_exists",
            collection: collection.clone(),
            applied_fields,
            skipped_fields,
            version_id: current_collection_version(access, &collection).await?,
        });
    }

    let patched = access
        .patch_collection_schema(&collection, &patch_to_apply)
        .await?;
    let version_id = patched
        .get("VersionID")
        .and_then(Value::as_str)
        .map(str::to_owned);

    Ok(SchemaApplyPatchResult {
        path: path_label.to_owned(),
        status: "applied",
        collection,
        applied_fields,
        skipped_fields,
        version_id,
    })
}

async fn collection_field_names(
    access: &ConfigAccess,
    collection: &str,
) -> Result<BTreeSet<String>> {
    access
        .collection_fields(collection)
        .await?
        .ok_or_else(|| anyhow::anyhow!("collection {collection} does not exist"))
}

async fn current_collection_version(
    access: &ConfigAccess,
    collection: &str,
) -> Result<Option<String>> {
    Ok(access
        .collection_version(collection)
        .await?
        .and_then(|version| {
            version
                .get("VersionID")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }))
}

pub(crate) fn parse_and_validate_patch_targets(
    pack_label: &str,
    path_label: &str,
    raw: &str,
) -> Result<(Value, String)> {
    let value = serde_json::from_str::<Value>(raw)
        .with_context(|| format!("parsing schema patch JSON {path_label}"))?;
    let patch = normalize_patch_value(value)?;
    let collection = collection_name_from_patch(&patch)?;
    let ops = patch
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("schema patch must be a JSON Patch array"))?;
    for op in ops {
        for key in ["path", "from"] {
            if let Some(target) = op
                .get(key)
                .and_then(Value::as_str)
                .and_then(|path| path.split('/').find(|segment| !segment.is_empty()))
            {
                if gents_store::schema::catalog::is_runtime_collection(target) {
                    return Err(
                        crate::pack::collection_ownership::CollectionOwnershipError::RuntimeCollision {
                            pack: pack_label.to_owned(),
                            collection: target.to_owned(),
                        }
                        .into(),
                    );
                }
            }
        }
    }
    additive_field_ops(&collection, &patch)?;
    Ok((patch, collection))
}

fn normalize_patch_value(value: Value) -> Result<Value> {
    if let Some(patch) = value.get("Patch").or_else(|| value.get("patch")) {
        return normalize_patch_value(patch.clone());
    }
    if !value.is_array() {
        anyhow::bail!("schema patch must be a JSON Patch array or an object with Patch/patch");
    }
    Ok(value)
}

fn collection_name_from_patch(patch: &Value) -> Result<String> {
    let path = patch
        .as_array()
        .and_then(|ops| ops.first())
        .and_then(|op| op.get("path"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("schema patch must start with an op containing path"))?;
    let collection = path
        .split('/')
        .find(|segment| !segment.is_empty())
        .ok_or_else(|| anyhow::anyhow!("schema patch path has no collection name: {path}"))?;
    Ok(collection.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FieldAdd {
    index: usize,
    name: String,
}

fn additive_field_ops(collection: &str, patch: &Value) -> Result<Vec<FieldAdd>> {
    let ops = patch
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("schema patch must be a JSON Patch array"))?;
    anyhow::ensure!(
        !ops.is_empty(),
        "schema patch must contain at least one operation"
    );
    let expected_path = format!("/{collection}/Fields/-");
    let mut fields = Vec::with_capacity(ops.len());
    for (index, op) in ops.iter().enumerate() {
        let op_name = op.get("op").and_then(Value::as_str).unwrap_or_default();
        let path = op.get("path").and_then(Value::as_str).unwrap_or_default();
        anyhow::ensure!(
            op_name == "add" && path == expected_path,
            "pack schema patches support only additive field operations (op \"add\" at {expected_path:?}); got op {op_name:?} at {path:?}. Nothing was published"
        );
        let Some(name) = op
            .get("value")
            .and_then(|value| value.get("Name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            anyhow::bail!(
                "pack schema patch add operation at index {index} must carry a non-empty field Name. Nothing was published"
            );
        };
        fields.push(FieldAdd {
            index,
            name: name.to_string(),
        });
    }
    Ok(fields)
}

fn filter_existing_field_adds(
    patch: &Value,
    field_adds: &[FieldAdd],
    existing_fields: &BTreeSet<String>,
) -> Result<(Value, Vec<String>, Vec<String>)> {
    if field_adds.is_empty() {
        return Ok((patch.clone(), Vec::new(), Vec::new()));
    }

    let mut applied_fields = Vec::new();
    let mut skipped_fields = Vec::new();
    let mut skip_indexes = BTreeSet::new();
    for field in field_adds {
        if existing_fields.contains(&field.name) {
            skipped_fields.push(field.name.clone());
            skip_indexes.insert(field.index);
        } else {
            applied_fields.push(field.name.clone());
        }
    }

    let ops = patch
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("schema patch must be a JSON Patch array"))?;
    let filtered = ops
        .iter()
        .enumerate()
        .filter(|(index, _)| !skip_indexes.contains(index))
        .map(|(_, op)| op.clone())
        .collect::<Vec<_>>();
    Ok((Value::Array(filtered), applied_fields, skipped_fields))
}

#[cfg(test)]
mod pack_schema_tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[nuclei::test]
    async fn cli_sdl_apply_checks_contracts_and_reports_reinstall_accurately() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("widget.graphql");
        let node = std::sync::Arc::new(defra_node::Node::builder().build().await.unwrap());
        let access = ConfigAccess::local(node.clone());
        fs::write(&path, "type Widget { message: String }").unwrap();
        assert_eq!(
            apply_sdl_file(&access, &path, false).await.unwrap().status,
            "applied"
        );
        assert_eq!(
            apply_sdl_file(&access, &path, false).await.unwrap().status,
            "already_exists"
        );
        fs::write(&path, "type Widget { message: Int }").unwrap();
        let error = apply_sdl_file(&access, &path, false).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("does not match requested schema"),
            "{error:#}"
        );
        fs::write(
            &path,
            "type Widget { message: String } type OtherWidget { message: String }",
        )
        .unwrap();
        assert!(apply_sdl_file(&access, &path, false).await.is_err());
        assert!(node.get_collection("OtherWidget").unwrap().is_none());
        fs::write(&path, "type Widget { message: String pending: String }").unwrap();
        let inputs = discover_schema_inputs(dir.path(), &[]).unwrap();
        let error = apply_schema_inputs(&access, dir.path(), &inputs)
            .await
            .unwrap_err();
        assert!(
            error.chain().any(|cause| matches!(
                cause.downcast_ref::<gents_store::config_client::SchemaInstallError>(),
                Some(gents_store::config_client::SchemaInstallError::FieldsPending { .. })
            )),
            "{error:#}"
        );
        assert!(!access
            .collection_fields("Widget")
            .await
            .unwrap()
            .unwrap()
            .contains("pending"));
    }

    #[test]
    fn pack_schema_phase_omits_empty_registered_policies_and_serializes_present_ones() {
        let empty = PackSchemaPhase {
            status: "schema_applied",
            root: "local/demo".to_owned(),
            schema_files: Vec::new(),
            patch_files: Vec::new(),
            registered_policies: Vec::new(),
        };
        let empty_json = serde_json::to_value(&empty).unwrap();
        assert!(empty_json.get("registered_policies").is_none());

        let populated = PackSchemaPhase {
            status: "schema_applied",
            root: "local/demo".to_owned(),
            schema_files: Vec::new(),
            patch_files: Vec::new(),
            registered_policies: vec![
                RegisteredPolicy {
                    pack: "local/alpha".to_owned(),
                    name: "PackPolicy".to_owned(),
                    id: "abc123".to_owned(),
                },
                RegisteredPolicy {
                    pack: "local/beta".to_owned(),
                    name: "PackPolicy".to_owned(),
                    id: "def456".to_owned(),
                },
            ],
        };
        let populated_json = serde_json::to_value(&populated).unwrap();
        assert_eq!(
            populated_json["registered_policies"],
            serde_json::json!([
                { "pack": "local/alpha", "name": "PackPolicy", "id": "abc123" },
                { "pack": "local/beta", "name": "PackPolicy", "id": "def456" },
            ])
        );
    }
}
