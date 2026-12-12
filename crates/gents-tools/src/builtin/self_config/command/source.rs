//! `config source`: source workspaces held on the node as documents. The
//! calling Agent writes the header and files; the Node reads the snapshot a
//! build attests and writes every receipt. What an install admits and what a
//! refusal names next are the decisions of `source_install`.

mod build;
mod files;
pub(super) mod help;
mod install;
mod receipts;

use super::*;
use chrono::Utc;
use gents_documents::source_workspace::{
    admitted_tags, canonical_tags, create_workspace, delete_workspace_checked, files_admitted,
    find_workspace, grant_reader, list_workspaces, put_file, read_tree, read_workspace,
    revoke_reader, spec_admitted, update_workspace, workspace_delete_digest, FileContent,
    NewWorkspace, SourceKind, SourceTree, SourceWorkspaceError, StoredWorkspace, WorkspaceChange,
};
use gents_session::session::output_render::ordered;
use gents_store::config_client::ConfigAccess;

const UPDATE_FIELDS: [&str; 5] = ["spec", "description", "display_name", "tags", "files"];

/// The `set` and `clear` of a source call, by field.
#[derive(Default)]
pub(super) struct SourceFields {
    set: BTreeMap<String, Value>,
    clear: BTreeSet<String>,
}

impl SourceFields {
    pub(super) fn of(parsed: &ParsedArgs, allowed: &[&str]) -> Result<Self> {
        let mut fields = Self::default();
        for assignment in parsed.options.get("set").into_iter().flatten() {
            let (field, raw) = assignment
                .split_once('=')
                .context("--set must be FIELD=JSON; strings need JSON quotes")?;
            anyhow::ensure!(
                allowed.contains(&field),
                "source does not set {field:?} here; it sets {}",
                allowed.join(", ")
            );
            let value = serde_json::from_str(raw)
                .with_context(|| format!("invalid JSON value for field {field:?}"))?;
            anyhow::ensure!(
                fields.set.insert(field.to_owned(), value).is_none(),
                "field {field:?} was supplied more than once"
            );
        }
        for field in parsed.options.get("clear").into_iter().flatten() {
            anyhow::ensure!(
                matches!(field.as_str(), "description" | "display_name" | "tags")
                    && allowed.contains(&field.as_str()),
                "source does not clear {field:?}; it clears description, display_name and tags"
            );
            anyhow::ensure!(
                !fields.set.contains_key(field) && fields.clear.insert(field.clone()),
                "field {field:?} was supplied more than once"
            );
        }
        Ok(fields)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.set.is_empty() && self.clear.is_empty()
    }

    fn text(&self, field: &str) -> Result<Option<Option<&str>>> {
        if self.clear.contains(field) {
            return Ok(Some(None));
        }
        self.set
            .get(field)
            .map(|value| {
                value
                    .as_str()
                    .map(Some)
                    .with_context(|| format!("set.{field} is a string"))
            })
            .transpose()
    }

    fn tags(&self) -> Result<Option<Vec<String>>> {
        if self.clear.contains("tags") {
            return Ok(Some(Vec::new()));
        }
        self.set
            .get("tags")
            .map(|value| {
                serde_json::from_value::<Vec<String>>(value.clone())
                    .context("set.tags is a list of strings")
            })
            .transpose()
    }

    pub(super) fn kind(&self) -> Result<Option<SourceKind>> {
        self.set
            .get("kind")
            .map(|value| {
                serde_json::from_value(value.clone())
                    .context("set.kind is one of plugin, lens, page, view")
            })
            .transpose()
    }

    /// The files `set.files` puts, each admitted alone and all as one tree.
    pub(super) fn files(&self) -> Result<BTreeMap<String, String>> {
        let Some(value) = self.set.get("files") else {
            return Ok(BTreeMap::new());
        };
        let files: BTreeMap<String, String> = serde_json::from_value(value.clone())
            .context("set.files is an object of PATH: TEXT")?;
        let contents: Vec<(&str, FileContent<'_>)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), FileContent::Text(text)))
            .collect();
        files_admitted(&contents)?;
        Ok(files)
    }

    /// Every field of the call decoded and admitted for a workspace of
    /// `kind`, so a refused call writes nothing; returns the files it puts.
    fn checked(&self, kind: SourceKind) -> Result<BTreeMap<String, String>> {
        self.text("display_name")?;
        self.text("description")?;
        if let Some(tags) = self.tags()? {
            admitted_tags(&tags).ok_or(SourceWorkspaceError::Tags)?;
        }
        if let Some(spec) = self.set.get("spec") {
            spec_admitted(kind, spec)?;
        }
        self.files()
    }
}

fn no_workspace(id: &str) -> anyhow::Error {
    CommandGuidance {
        message: format!("source {id} does not exist on this node, or this agent cannot read it."),
        next_call: json!({"argv":["source","list"]}),
    }
    .into()
}

pub(super) fn listed(workspace: &StoredWorkspace) -> Value {
    let document = &workspace.document;
    json!({
        "id": document.workspace_id,
        "kind": document.kind,
        "tags": document.tags,
        "description": document.description,
        "files": document.file_count,
        "updated_at": document.updated_at,
    })
}

pub(super) fn file_index(tree: &SourceTree) -> Vec<Value> {
    let mut files: Vec<Value> = tree
        .files
        .iter()
        .map(|file| {
            json!({
                "path": file.document.path,
                "bytes": file.document.facts().bytes,
                "hash": file.document.hash(),
            })
        })
        .collect();
    files.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));
    files
}

impl ConfigCommandTool {
    pub(super) async fn source(&self, argv: &[String]) -> Result<String> {
        self.ensure_resource("tools")?;
        let Some((verb, rest)) = argv.split_first() else {
            bail!("source requires a verb; see [\"help\",\"source\"]");
        };
        match (verb.as_str(), rest.first().map(String::as_str)) {
            ("list", _) => self.source_list(rest).await,
            ("get", _) => self.source_get(rest).await,
            ("create", _) => self.source_create(rest).await,
            ("update", _) => self.source_update(rest).await,
            ("preview", Some("delete")) => self.source_preview_delete(&rest[1..]).await,
            ("delete", _) => self.source_delete(rest).await,
            ("tag", _) => self.source_tag(rest, true).await,
            ("untag", _) => self.source_tag(rest, false).await,
            ("grant", _) => self.source_reader(rest, true).await,
            ("revoke", _) => self.source_reader(rest, false).await,
            ("file", _) => self.source_file(rest).await,
            ("build", _) => self.source_build(rest).await,
            ("run", _) => self.source_run(rest).await,
            ("preview", Some("install")) => self.source_install(&rest[1..], false).await,
            ("install", _) => self.source_install(rest, true).await,
            ("receipts", _) => self.source_receipts(rest).await,
            _ => Err(CommandGuidance {
                message: format!(
                    "unknown source command {:?}; source has list, get, create, update, preview delete, delete, tag, untag, grant, revoke, file, build, run, preview install, install and receipts.",
                    argv.join(" ")
                ),
                next_call: json!({"argv":["help","source"]}),
            }
            .into()),
        }
    }

    /// The Node's own access: it reads the snapshot a build attests and
    /// writes every receipt.
    pub(super) fn source_node(&self) -> Result<(ConfigAccess, identity::Did)> {
        let node = identity::Did::new(self.node_did.clone())
            .map_err(|error| anyhow!("the node DID is not ACP-addressable: {error}"))?;
        Ok((
            ConfigAccess::local_as(self.node.clone(), node.clone()),
            node,
        ))
    }

    pub(super) async fn source_node_doc(&self) -> Result<String> {
        let binding = self.core.refresh_node_binding().await?;
        let (access, _) = self.source_node()?;
        let owner = self.node_did.as_str();
        access
            .transact_readonly("source.node", |txn| {
                let binding = binding.as_ref();
                Box::pin(async move {
                    gents_documents::configuration_node_doc(txn, owner, binding).await
                })
            })
            .await
    }

    /// The workspace `id` names, as the calling Agent reads it.
    pub(super) async fn source_workspace(&self, id: &str) -> Result<StoredWorkspace> {
        self.source_workspace_if_present(id)
            .await?
            .ok_or_else(|| no_workspace(id))
    }

    pub(super) async fn source_workspace_if_present(
        &self,
        id: &str,
    ) -> Result<Option<StoredWorkspace>> {
        let owner = self.node_did.as_str();
        Ok(self
            .core
            .access()?
            .transact_readonly("source.find", |txn| {
                Box::pin(async move { find_workspace(txn, owner, id).await })
            })
            .await?)
    }

    pub(super) async fn source_tree(&self, workspace: &StoredWorkspace) -> Result<SourceTree> {
        let doc_id = workspace.doc_id.as_str();
        self.core
            .access()?
            .transact_readonly("source.tree", |txn| {
                Box::pin(async move { read_tree(txn, doc_id).await })
            })
            .await?
            .ok_or_else(|| no_workspace(&workspace.document.workspace_id))
    }

    async fn source_list(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &["kind", "tag", "limit", "cursor"],
                "source list takes options kind, tag (repeatable; every one must be present), limit and cursor",
            )),
        )?;
        anyhow::ensure!(
            parsed.positionals.is_empty(),
            "source list takes no ID; use [\"source\",\"get\",ID]"
        );
        let kind: Option<SourceKind> = parsed
            .one("kind")?
            .map(|kind| serde_json::from_value(json!(kind)))
            .transpose()
            .context("options.kind is one of plugin, lens, page, view")?;
        let tags = parsed.options.get("tag").cloned().unwrap_or_default();
        let limit = parse_limit(&parsed)?;
        let cursor = parsed.one("cursor")?;
        let owner = self.node_did.as_str();
        let mut workspaces = self
            .core
            .access()?
            .transact_readonly("source.list", |txn| {
                let tags = &tags;
                Box::pin(async move { list_workspaces(txn, owner, kind, tags).await })
            })
            .await?;
        workspaces
            .sort_by(|left, right| left.document.workspace_id.cmp(&right.document.workspace_id));
        let total = workspaces.len();
        let remaining: Vec<&StoredWorkspace> = workspaces
            .iter()
            .filter(|workspace| cursor.is_none_or(|c| workspace.document.workspace_id.as_str() > c))
            .collect();
        let truncated = remaining.len() > limit;
        let items: Vec<Value> = remaining.iter().take(limit).map(|ws| listed(ws)).collect();
        let next_cursor = truncated
            .then(|| {
                items
                    .last()
                    .and_then(|item| item["id"].as_str())
                    .map(ToOwned::to_owned)
            })
            .flatten();
        let next_call = match &next_cursor {
            Some(next) => {
                let mut options = serde_json::Map::new();
                if let Some(kind) = kind {
                    options.insert("kind".into(), json!(kind));
                }
                if !tags.is_empty() {
                    options.insert("tag".into(), json!(tags));
                }
                options.insert("limit".into(), json!(limit));
                options.insert("cursor".into(), json!(next));
                json!({"argv":["source","list"],"options":options})
            }
            None => json!({"argv":["source","get","<ID>"]}),
        };
        ordered! {
            "items": items,
            "page": json!({
                "limit": limit,
                "total": total,
                "returned": items.len(),
                "truncated": truncated,
                "next_cursor": next_cursor,
            }),
            "next_call": next_call,
        }
        .pretty()
    }

    async fn source_get(&self, argv: &[String]) -> Result<String> {
        let [id] = argv else {
            bail!("source get takes one workspace ID");
        };
        let workspace = self.source_workspace(id).await?;
        let tree = self.source_tree(&workspace).await?;
        let digest = tree.digest();
        let attested = self.source_receipt_rows(&workspace.doc_id).await?;
        let newest = |phase: &str| {
            attested
                .own
                .iter()
                .rev()
                .find(|row| row.document.phase == phase)
                .map(receipts::summary)
        };
        let build = newest("build");
        let current = build
            .as_ref()
            .map(|build| digest.is_some() && build["source_digest"].as_str() == digest.as_deref());
        let document = &workspace.document;
        ordered! {
            "id": document.workspace_id,
            "kind": document.kind,
            "display_name": document.display_name,
            "description": document.description,
            "tags": document.tags,
            "spec": document.spec,
            "files": file_index(&tree),
            "source_digest": digest,
            "build": build,
            "build_current": current,
            "install": newest("install"),
            "untrusted_receipts": attested.others.len(),
            "next_call": json!({"argv":["source","build",id]}),
        }
        .pretty()
    }

    /// Creates the workspace `id` from `fields` and puts each of its files.
    pub(super) async fn source_create_from(
        &self,
        id: &str,
        fields: &SourceFields,
    ) -> Result<String> {
        if !gents_documents::pack_spec::is_valid_pack_name(id) {
            if let Some(suggested) = gents_documents::suggest_snake_case_name(id) {
                bail!(
                    "source ID {id:?} must be snake_case (lowercase letters, digits and underscores, starting with a letter); try {suggested:?}"
                );
            }
            bail!(
                "source ID {id:?} must be snake_case: lowercase letters, digits and underscores, starting with a letter"
            );
        }
        let kind = fields
            .kind()?
            .context("source create needs set.kind: plugin, lens, page or view")?;
        let spec = fields
            .set
            .get("spec")
            .context("source create needs set.spec; see [\"help\",\"source\",KIND]")?;
        let files = fields.checked(kind)?;
        let tags = fields.tags()?.unwrap_or_default();
        let display_name = fields.text("display_name")?.flatten();
        let description = fields.text("description")?.flatten();
        let node_doc = self.source_node_doc().await?;
        let owner = self.node_did.as_str();
        let access = self.core.access()?;
        self.execution.enter_mutation();
        let doc_id = access
            .transact_write("source.create", |txn| {
                let (node_doc, tags, files) = (&node_doc, &tags, &files);
                Box::pin(async move {
                    let now = Utc::now();
                    let doc_id = create_workspace(
                        txn,
                        node_doc,
                        &NewWorkspace {
                            workspace_id: id,
                            node_did: owner,
                            kind,
                            display_name,
                            description,
                            spec,
                            tags,
                        },
                        now,
                    )
                    .await?;
                    for (path, text) in files {
                        put_file(txn, &doc_id, path, FileContent::Text(text), now).await?;
                    }
                    Ok::<_, SourceWorkspaceError>(doc_id)
                })
            })
            .await
            .map_err(|error| match &error {
                SourceWorkspaceError::Store(store) if store.is_create_refused() => anyhow!(
                    "source {id} was not created: the node refused it. A workspace named {id} may already exist ([\"source\",\"get\",{id:?}]), or this agent may not create one"
                ),
                _ => anyhow::Error::new(error),
            })?;
        Ok(doc_id)
    }

    async fn source_create(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &["set"],
                "source create takes one workspace ID and set: kind, spec, description, display_name, tags and files; it takes no options",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source create takes one workspace ID");
        };
        let fields = SourceFields::of(
            &parsed,
            &[
                "kind",
                "spec",
                "description",
                "display_name",
                "tags",
                "files",
            ],
        )?;
        self.source_create_from(id, &fields).await?;
        let workspace = self.source_workspace(id).await?;
        ordered! {
            "created": listed(&workspace),
            "next_call": json!({"argv":["source","build",id]}),
        }
        .pretty()
    }

    /// Applies the header fields and `set.files` of `fields` to an existing
    /// workspace in one transaction, once every field of the call is admitted.
    pub(super) async fn source_update_from(
        &self,
        workspace: &StoredWorkspace,
        fields: &SourceFields,
    ) -> Result<()> {
        let files = fields.checked(workspace.document.kind)?;
        let tags = fields.tags()?;
        let change = WorkspaceChange {
            display_name: fields.text("display_name")?,
            description: fields.text("description")?,
            spec: fields.set.get("spec"),
            tags: tags.as_deref(),
        };
        let has_header = change.display_name.is_some()
            || change.description.is_some()
            || change.spec.is_some()
            || change.tags.is_some();
        let (doc_id, kind) = (workspace.doc_id.as_str(), workspace.document.kind);
        self.execution.enter_mutation();
        Ok(self
            .core
            .access()?
            .transact_write("source.update", |txn| {
                let (change, files) = (&change, &files);
                Box::pin(async move {
                    let now = Utc::now();
                    if has_header {
                        update_workspace(txn, doc_id, kind, change, now).await?;
                    }
                    for (path, text) in files {
                        put_file(txn, doc_id, path, FileContent::Text(text), now).await?;
                    }
                    Ok::<_, SourceWorkspaceError>(())
                })
            })
            .await?)
    }

    async fn source_update(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &["set", "clear"],
                "source update takes one workspace ID, set (spec, description, display_name, tags, files) and clear (description, display_name, tags); it takes no options",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source update takes one workspace ID");
        };
        let fields = SourceFields::of(&parsed, &UPDATE_FIELDS)?;
        anyhow::ensure!(
            !fields.is_empty(),
            "source update needs set or clear: spec, description, display_name, tags, files"
        );
        let workspace = self.source_workspace(id).await?;
        self.source_update_from(&workspace, &fields).await?;
        let workspace = self.source_workspace(id).await?;
        ordered! {
            "updated": listed(&workspace),
            "next_call": json!({"argv":["source","build",id]}),
        }
        .pretty()
    }

    /// Reads the header, computes its tags and writes them in one
    /// transaction, so a concurrent tag or untag is rebuilt on what it wrote.
    async fn source_tag(&self, argv: &[String], add: bool) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &[],
                "source tag and untag take a workspace ID and at least one TAG; they take no options",
            )),
        )?;
        let Some((id, tags)) = parsed
            .positionals
            .split_first()
            .filter(|(_, tags)| !tags.is_empty())
        else {
            bail!("source tag and untag take a workspace ID and at least one TAG");
        };
        let workspace = self.source_workspace(id).await?;
        let doc_id = workspace.doc_id.as_str();
        self.execution.enter_mutation();
        let next = self
            .core
            .access()?
            .transact_signed_conflict_rebuild("source.tags", |txn| {
                Box::pin(async move {
                    let Some(header) = read_workspace(txn, doc_id).await? else {
                        return Ok(None);
                    };
                    let mut next = header.tags;
                    if add {
                        next.extend(tags.iter().cloned());
                    } else {
                        next.retain(|tag| !tags.contains(tag));
                    }
                    let next = canonical_tags(&next);
                    let change = WorkspaceChange {
                        tags: Some(&next),
                        ..WorkspaceChange::default()
                    };
                    update_workspace(txn, doc_id, header.kind, &change, Utc::now()).await?;
                    Ok::<_, SourceWorkspaceError>(Some(next))
                })
            })
            .await?
            .ok_or_else(|| no_workspace(id))?;
        ordered! {
            "id": id,
            "tags": next,
            "next_call": json!({"argv":["source","list"],"options":{"tag":next}}),
        }
        .pretty()
    }

    async fn source_reader(&self, argv: &[String], grant: bool) -> Result<String> {
        let [id, reader] = argv else {
            bail!("source grant and revoke take a workspace ID and the reader's DID");
        };
        let reader = identity::Did::new(reader.clone())
            .map_err(|error| anyhow!("{reader:?} is not a DID: {error}"))?;
        let workspace = self.source_workspace(id).await?;
        let doc_id = workspace.doc_id.as_str();
        self.execution.enter_mutation();
        self.core
            .access()?
            .transact_write("source.reader", |txn| {
                let reader = &reader;
                Box::pin(async move {
                    if grant {
                        grant_reader(txn, doc_id, reader).await
                    } else {
                        revoke_reader(txn, doc_id, reader).await
                    }
                })
            })
            .await?;
        ordered! {
            "id": id,
            "reader": reader.as_str(),
            "reads": grant,
            "next_call": json!({"argv":["source","get",id]}),
        }
        .pretty()
    }

    async fn source_preview_delete(&self, argv: &[String]) -> Result<String> {
        anyhow::ensure!(
            self.preview,
            "source preview delete is not granted for this agent"
        );
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &[],
                "source preview delete takes one workspace ID and no options",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source preview delete takes one workspace ID");
        };
        let workspace = self.source_workspace(id).await?;
        let tree = self.source_tree(&workspace).await?;
        let plan_digest = workspace_delete_digest(&workspace.doc_id, &tree);
        ordered! {
            "committed": false,
            "operation": "preview delete",
            "id": id,
            "kind": workspace.document.kind,
            "files": tree.files.len(),
            "plan_digest": plan_digest,
            "note": "No documents were changed. What was installed from this workspace stays installed.",
            "apply_with": json!({"argv":["source","delete",id],"options":{"digest":plan_digest}}),
        }
        .pretty()
    }

    async fn source_delete(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &["digest"],
                "source delete takes one workspace ID and options.digest from source preview delete",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source delete takes one workspace ID");
        };
        let Some(expected_digest) = parsed.one("digest")? else {
            return Err(CommandGuidance {
                message: format!("source delete needs options.digest from the preview of {id}."),
                next_call: json!({"argv":["source","preview","delete",id]}),
            }
            .into());
        };
        let workspace = self.source_workspace(id).await?;
        self.execution.enter_mutation();
        let digest = delete_workspace_checked(
            &self.core.access()?,
            &workspace.doc_id,
            expected_digest,
            Utc::now(),
        )
        .await
        .map_err(|error| match error {
            SourceWorkspaceError::DeleteDigestMismatch { .. } => CommandGuidance {
                message: format!(
                    "source {id} changed after the delete preview; preview delete again before deleting."
                ),
                next_call: json!({"argv":["source","preview","delete",id]}),
            }
            .into(),
            other => anyhow::Error::new(other),
        })?;
        let retired = self
            .source_retired(&workspace, digest.unwrap_or_default())
            .await;
        ordered! {
            "committed": true,
            "deleted": id,
            "retire_receipt": retired.as_ref().ok(),
            "receipt_error": retired.as_ref().err().map(|error| format!("{error:#}")),
            "note": "What was installed from this workspace stays installed.",
            "next_call": json!({"argv":["source","list"]}),
        }
        .pretty()
    }
}
