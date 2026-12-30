use anyhow::{bail, ensure, Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_protocol::tool_names::DB_TOOL_NAME;
use gents_store::config_client::ConfigAccess;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

mod correction;
mod help;
mod migration;
#[cfg(test)]
mod tests;

use correction::argument_correction;

pub fn help_paths() -> &'static [&'static str] {
    help::PATHS
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaParams {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Value>,
}

struct SchemaCommand {
    args: SchemaParams,
    preview: bool,
    digest: Option<String>,
}

impl SchemaCommand {
    fn parse(mut args: SchemaParams) -> Result<Self> {
        let preview = args.argv.get(1).is_some_and(|word| word == "preview");
        if preview {
            args.argv.remove(1);
        }
        let words: Vec<_> = args.argv.iter().map(String::as_str).collect();
        let takes_id = matches!(
            words.as_slice(),
            [
                "collection",
                "get" | "update" | "materialize" | "empty" | "remove",
                _
            ] | ["version", "list" | "get" | "activate", _]
        );
        if takes_id {
            let id = args.argv.pop().unwrap();
            ensure!(
                args.target_id.as_ref().is_none_or(|value| value == &id),
                "positional ID conflicts with target_id; supply one ID"
            );
            args.target_id = Some(id);
        }
        let digest = args
            .options
            .remove("digest")
            .map(|value| {
                value
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .context("options.digest must be a nonempty string returned by preview")
            })
            .transpose()?;
        Ok(Self {
            args,
            preview,
            digest,
        })
    }
}

/// Encode `SchemaParams` as arguments to the unified `db` tool (`argv: ["schema", ...]`).
pub fn db_schema_args(args: &SchemaParams) -> Value {
    if args.argv.first().is_some_and(|word| word == "help") {
        let mut argv = vec!["help".to_owned(), "schema".to_owned()];
        argv.extend(args.argv.iter().skip(1).cloned());
        return json!({"argv": argv});
    }
    let mut argv = Vec::with_capacity(args.argv.len() + 1);
    argv.push("schema".to_owned());
    argv.extend(args.argv.iter().cloned());
    let mut options = args.options.clone();
    if let Some(target_id) = &args.target_id {
        options.insert("target_id".to_owned(), Value::String(target_id.clone()));
    }
    if options.is_empty() {
        json!({"argv": argv})
    } else {
        json!({"argv": argv, "options": options})
    }
}

pub(crate) fn suggest_db_args(mut params: SchemaParams) -> Value {
    params.argv = gents_protocol::tool_names::normalize_schema_read_alias(&params.argv);
    if let Some((_, corrected)) = argument_correction(&params) {
        return db_schema_args(&corrected);
    }
    db_schema_args(&params)
}

fn db_schema_help_call(topic: &[&str]) -> Value {
    let mut argv = vec!["help".to_owned(), "schema".to_owned()];
    argv.extend(topic.iter().map(|word| (*word).to_owned()));
    json!({"tool": DB_TOOL_NAME, "args": {"argv": argv}})
}

fn preview_call(args: &SchemaParams) -> SchemaParams {
    let mut next = args.clone();
    next.argv.insert(1, "preview".into());
    next.options.remove("digest");
    next
}

fn apply_call(args: &SchemaParams, digest: &str) -> SchemaParams {
    let mut next = args.clone();
    next.options.insert("digest".into(), json!(digest));
    next
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct SchemaError {
    message: String,
    store_unavailable: bool,
}

impl SchemaError {
    fn refusal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            store_unavailable: false,
        }
    }

    pub(crate) fn is_store_unavailable(&self) -> bool {
        self.store_unavailable
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SchemaIdentityError {
    #[error(transparent)]
    InvalidDid(#[from] identity::Error),
    #[error(fmt = gents_protocol::error_chain::held)]
    ConfigClient(#[from] gents_store::config_client::ConfigClientError),
}

#[derive(Debug, thiserror::Error)]
enum SchemaCommandError {
    #[error("missing or stale digest: run the returned preview call, inspect the effect, then use its next_call. options.digest binds the command and observed schema")]
    DigestMismatch,
    #[error("SDL definition is invalid")]
    Sdl(#[source] anyhow::Error),
    #[error("{}", view_guidance(.0))]
    View(#[source] gents_store::config_client::SchemaViewError),
    #[error("{}", view_change_guidance(.0))]
    ViewChange(#[source] gents_store::config_client::SchemaViewError),
    #[error(
        "{collection} was not patched: a patch that carries a migration needs the get-collection, patch-collection and set-migration node permissions, and this agent lacks {missing_list}; the node's administrator grants them",
        missing_list = format_missing_permissions(.missing)
    )]
    MigrationPermissionRefused {
        collection: String,
        missing: Vec<gents_store::config_client::schema_gate::SchemaPermission>,
    },
    #[error("{}", collection_not_found_message(.collection, .available.as_ref().map(|(names, extra)| (names.as_slice(), *extra))))]
    CollectionNotFound {
        collection: String,
        available: Option<(Vec<String>, usize)>,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

fn collection_not_found_message(collection: &str, available: Option<(&[String], usize)>) -> String {
    match available {
        Some(([], _)) => format!(
            "collection {collection:?} not found; no application collections are installed yet. Use schema collection list (or options.scope = \"all\" to include runtime collections)"
        ),
        Some((names, extra)) => {
            let suffix = if extra > 0 {
                format!(" (and {extra} more)")
            } else {
                String::new()
            };
            format!(
                "collection {collection:?} not found; available application collections: {}{suffix}. Use schema collection list (or options.scope = \"all\" for runtime collections)",
                names.join(", ")
            )
        }
        None => format!(
            "collection {collection:?} not found; use schema collection list (or options.scope = \"all\" for runtime collections) to inspect installed collections"
        ),
    }
}

async fn collection_not_found(access: &ConfigAccess, name: &str) -> SchemaCommandError {
    const MAX_LISTED: usize = 20;
    let available = access.collection_names().await.ok().map(|names| {
        let mut app: Vec<String> = names
            .into_iter()
            .filter(|n| !gents_store::schema::catalog::is_runtime_collection(n))
            .collect();
        let extra = app.len().saturating_sub(MAX_LISTED);
        app.truncate(MAX_LISTED);
        (app, extra)
    });
    SchemaCommandError::CollectionNotFound {
        collection: name.to_owned(),
        available,
    }
}

fn format_missing_permissions(
    missing: &[gents_store::config_client::schema_gate::SchemaPermission],
) -> String {
    missing
        .iter()
        .copied()
        .map(gents_store::config_client::schema_gate::SchemaPermission::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

impl SchemaCommandError {
    /// The error whose `source()` chain holds every cause. `Other` is
    /// transparent, so its own chain starts past the error it wraps.
    fn chain(&self) -> &(dyn std::error::Error + 'static) {
        match self {
            Self::Other(error) => error.as_ref(),
            Self::DigestMismatch
            | Self::Sdl(_)
            | Self::View(_)
            | Self::ViewChange(_)
            | Self::MigrationPermissionRefused { .. }
            | Self::CollectionNotFound { .. } => self,
        }
    }

    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Other(error) => error,
            Self::DigestMismatch
            | Self::Sdl(_)
            | Self::View(_)
            | Self::ViewChange(_)
            | Self::MigrationPermissionRefused { .. }
            | Self::CollectionNotFound { .. } => anyhow::Error::new(self),
        }
    }
}

fn view_refused(
    error: &gents_store::config_client::SchemaViewError,
) -> Option<&gents_store::config_client::SchemaViewRefused> {
    match error {
        gents_store::config_client::SchemaViewError::Refused(refused) => Some(refused),
        _ => None,
    }
}

const VIRTUAL_VIEW_HELP: [&str; 4] = ["help", "schema", "views", "virtual"];

/// What to tell a refused `view create` caller and the call that helps next
/// (Lean `SchemaView.sourceRefusal`): only a materialized view becomes
/// admissible by `@materialized(if: false)`; a `@downsample` target stays a
/// downsample with it, a view reading a protected collection through an
/// existing copy is refused whatever its own storage, and no storage makes a
/// view's own `@policy` admissible.
pub(crate) fn view_advice(
    error: &gents_store::config_client::SchemaViewError,
) -> Option<(&'static str, Vec<&'static str>)> {
    use gents_store::config_client::{SchemaViewRefusal, ViewStorage};
    let refused = view_refused(error)?;
    Some(match (refused.refusal, refused.storage, refused.behind_copy) {
        (SchemaViewRefusal::ProtectedSource, _, true) => ("The source query reads a collection that has a @policy through an existing materialized view or downsample, which holds a copy of it that every reader gets. No view may read that copy. Select the protected collection itself in the source query of a virtual view (@materialized(if: false)), which shows each reader only what its @policy lets that reader read. Then preview again", VIRTUAL_VIEW_HELP.to_vec()),
        (SchemaViewRefusal::ProtectedSource, ViewStorage::Downsample, false) => ("A @downsample stores windows computed from its source without access control, so its source may not read a collection that has a @policy. @materialized(if: false) does not change that: a @downsample target is always stored. Downsample a collection without a @policy, or read the protected collection per reader through a virtual view that is not a downsample. Then preview again", vec!["help", "schema", "collections", "downsample"]),
        (SchemaViewRefusal::ProtectedSource, _, false) => ("A materialized view stores a copy of its source that every reader of the view gets, so it may not read a collection that has a @policy. Add @materialized(if: false) to the view's type: a virtual view is computed on each read and shows each reader only what the source's @policy lets that reader read. Then preview again", VIRTUAL_VIEW_HELP.to_vec()),
        (SchemaViewRefusal::TargetPolicy, ViewStorage::Downsample, _) => ("A @policy on a @downsample target keeps no reader from its windows, so it is refused. Remove it from the target's type, and downsample only a collection whose aggregates every reader of this node may see. Then preview again", vec!["help", "schema", "collections", "downsample"]),
        (SchemaViewRefusal::TargetPolicy, _, _) => ("A @policy on a view is never checked when the view is read. Remove it from the view's type; a virtual view (@materialized(if: false)) already limits each reader to what the source collection's @policy allows. Then preview again", VIRTUAL_VIEW_HELP.to_vec()),
        (SchemaViewRefusal::RuntimeSource, _, _) => ("A view reads application collections only. Name one from the recovery call's listing as the source", vec!["schema", "collection", "list"]),
        (SchemaViewRefusal::SourceUnknown, _, _) => ("The source query reads a collection this node does not hold. Name one from the recovery call's listing, or create it first with schema collection create", vec!["schema", "collection", "list"]),
    })
}

fn view_guidance(error: &gents_store::config_client::SchemaViewError) -> &'static str {
    view_advice(error).map_or(
        "The view could not be checked against its source",
        |advice| advice.0,
    )
}

fn view_recovery(
    error: &gents_store::config_client::SchemaViewError,
    args: &SchemaParams,
) -> Value {
    match view_advice(error) {
        Some((_, argv)) => json!({"tool":DB_TOOL_NAME,"args":{"argv":argv}}),
        None => help_call(args),
    }
}

fn view_change_guidance(error: &gents_store::config_client::SchemaViewError) -> &'static str {
    match view_refused(error) {
        Some(_) => "This change would leave a view the node may not hold; the view and the collection it is refused over are named below. A view that stores a copy of its source (a materialized view or a @downsample) may not read a collection that has a @policy, a view reads application collections only, and no view carries a @policy of its own. Keep the collection as it is, or first replace that view with a virtual one (@materialized(if: false)). Then preview again",
        None => "The change could not be checked against the views it would leave",
    }
}

/// A store failure of a schema change: a refused view as its own refusal,
/// anything else as the store reported it.
fn view_change_failure(error: gents_store::config_client::SchemaViewError) -> SchemaCommandError {
    match error {
        gents_store::config_client::SchemaViewError::ConfigClient(error) => {
            SchemaCommandError::Other(error.into())
        }
        gents_store::config_client::SchemaViewError::Permission(error) => match *error {
            gents_store::config_client::schema_gate::SchemaChangeError::Refused {
                missing, ..
            } => SchemaCommandError::Other(anyhow::anyhow!(
                "collection was not patched: patching a collection needs the get-collection and patch-collection node permissions, and this agent lacks {}; the node's administrator grants them",
                json!(missing)
            )),
            other => SchemaCommandError::Other(other.into()),
        },
        error => SchemaCommandError::ViewChange(error),
    }
}

enum CleanupTarget {
    Ready(Value),
    Refused(CleanupRefusal),
    NotFound(SchemaCommandError),
}
/// Why an application collection cannot be emptied or removed yet.
#[derive(Debug, thiserror::Error)]
enum CleanupRefusal {
    #[error("{collection} is still in use; release every user in recovery.release_first, then preview again")]
    InUse {
        collection: String,
        users: Vec<gents_pack::pack::collection_ownership::CollectionUser>,
    },
    #[error("{}", not_empty_message(.collection, *.documents, *.deleted_documents))]
    NotEmpty {
        collection: String,
        documents: usize,
        deleted_documents: usize,
    },
}

fn not_empty_message(collection: &str, documents: usize, deleted_documents: usize) -> String {
    let deleted = if deleted_documents > 0 {
        format!(" (including {deleted_documents} soft-deleted tombstone(s))")
    } else {
        String::new()
    };
    format!(
        "{collection} holds {documents} document(s){deleted} and DefraDB removes only an empty collection; empty it with the recovery call, then preview remove again"
    )
}

impl CleanupRefusal {
    fn recovery(&self, args: &SchemaParams) -> Value {
        match self {
            Self::InUse { users, .. } => {
                json!({"release_first":users,"then":{"tool":DB_TOOL_NAME,"args":db_schema_args(&preview_call(args))}})
            }
            Self::NotEmpty { collection, .. } => {
                json!({"tool":DB_TOOL_NAME,"args":{"argv":["schema","collection","preview","empty",collection]}})
            }
        }
    }
}

#[derive(Clone)]
pub struct SchemaTool {
    access: ConfigAccess,
    node_did: String,
    home: Option<std::path::PathBuf>,
    /// The calling agent and whether it holds the `tools` category of
    /// `config`: what a create receipt needs to say how the new collection
    /// becomes writable, and one of the grants binding a lens needs.
    caller: Option<(String, bool)>,
    skill_pointers: Arc<crate::skill_pointer::SkillPointers>,
}

impl SchemaTool {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn new(node: Arc<EmbeddedNode>) -> Self {
        let node_did = node.node_identity_did().unwrap_or_default().to_owned();
        Self {
            access: match identity::Did::new(node_did.as_str()) {
                Ok(actor) => ConfigAccess::local_as(node, actor),
                Err(_) => ConfigAccess::local(node),
            },
            node_did,
            home: None,
            caller: None,
            skill_pointers: Arc::default(),
        }
    }

    /// `node_did` owns the configuration, and `home` holds the installed
    /// packs, that collection cleanup checks for remaining users.
    pub fn for_managed_agent(
        node: Arc<EmbeddedNode>,
        node_did: &str,
        home: Option<&std::path::Path>,
        agent: &dyn gents_store::identity::NodeIdentity,
    ) -> std::result::Result<Self, SchemaIdentityError> {
        Ok(Self {
            access: ConfigAccess::local_managed_agent(
                node,
                identity::Did::new(agent.did())?,
                agent,
            )?,
            node_did: node_did.to_owned(),
            home: home.map(ToOwned::to_owned),
            caller: Some((agent.did().to_owned(), false)),
            skill_pointers: Arc::default(),
        })
    }

    /// Whether the calling agent holds the `tools` category of `config`.
    pub fn with_tools_category(mut self, held: bool) -> Self {
        if let Some((_, holds_tools)) = &mut self.caller {
            *holds_tools = held;
        }
        self
    }

    /// Whether the caller holds the grants binding a lens needs
    /// (`source_install::install_grants`): this tool is the schema tool, and
    /// the tools category is the caller's.
    fn lens_grants_held(&self) -> bool {
        use crate::builtin::self_config::source_install::{install_grants, Grant};
        install_grants(gents_documents::source_workspace::SourceKind::Lens)
            .into_iter()
            .all(|grant| match grant {
                Grant::SchemaTool => true,
                Grant::ToolsCategory => self.caller.as_ref().is_some_and(|(_, held)| *held),
                Grant::PackAuthority | Grant::PackInstall => false,
            })
    }

    /// The skills in the caller's catalog its help pages and failures name.
    pub fn with_skill_pointers(
        mut self,
        skill_pointers: Arc<crate::skill_pointer::SkillPointers>,
    ) -> Self {
        self.skill_pointers = skill_pointers;
        self
    }

    /// How the calling agent writes to the collections it just created.
    async fn write_access(&self, collections: &[String]) -> Option<Value> {
        let (agent_did, holds_tools) = self.caller.as_ref()?;
        let datastore = crate::builtin::defra_write::load_caller_datastore(
            &self.access,
            &self.node_did,
            agent_did,
        )
        .await;
        Some(crate::builtin::defra_write::write_grant_guidance(
            datastore.as_ref(),
            collections,
            true,
            *holds_tools,
        ))
    }

    /// The application collection `name` and what emptying or removing it
    /// loses. Emptying leaves every reference intact, so its users are listed
    /// in the loss; removal is refused while any remain.
    async fn cleanup_target(&self, name: &str, remove: bool) -> Result<CleanupTarget> {
        ensure_application_collection(name)?;
        let access = &self.access;
        let Some(current) = access.collection_version(name).await? else {
            return Ok(CleanupTarget::NotFound(
                collection_not_found(access, name).await,
            ));
        };
        let users = gents_pack::pack::collection_ownership::application_collection_users(
            access,
            self.home.as_deref(),
            &self.node_did,
            name,
            None,
        )
        .await?;
        if remove && !users.is_empty() {
            return Ok(CleanupTarget::Refused(CleanupRefusal::InUse {
                collection: name.to_owned(),
                users,
            }));
        }
        let rows = access
            .execute(&format!(
                "{{ {name}(showDeleted: true) {{ _docID _deleted }} }}"
            ))
            .await?;
        let all_rows = rows["data"][name]
            .as_array()
            .context("document count query did not return rows")?;
        let documents = all_rows.len();
        let deleted_documents = all_rows
            .iter()
            .filter(|row| row["_deleted"].as_bool() == Some(true))
            .count();
        if remove && documents > 0 {
            return Ok(CleanupTarget::Refused(CleanupRefusal::NotEmpty {
                collection: name.to_owned(),
                documents,
                deleted_documents,
            }));
        }
        let versions = access.collection_versions().await?;
        let names = |key: &str| -> Vec<&Value> {
            current[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|index| index.get("Name").unwrap_or(index))
                .collect()
        };
        let mut loss = json!({
            "documents": documents,
            "indexes": names("Indexes"),
            "fulltext_indexes": names("FullTextIndexes"),
            "encrypted_indexes": names("EncryptedIndexes"),
            "versions": versions.iter().filter(|v| v["CollectionID"] == current["CollectionID"]).count(),
            "views_reading_it": versions
                .iter()
                .filter(|v| v["Query"]["Query"]["Name"].as_str() == Some(name))
                .filter_map(|v| v["Name"].as_str())
                .collect::<BTreeSet<_>>(),
        });
        if deleted_documents > 0 {
            loss["deleted_documents"] = json!(deleted_documents);
        }
        if !users.is_empty() {
            loss["still_used_by"] = json!(users);
        }
        if !current["Policy"].is_null() {
            loss["documents_note"] = json!("This collection has a document policy: the count covers only documents you can read, while cleanup removes every document.");
        }
        Ok(CleanupTarget::Ready(
            json!({"VersionID": current["VersionID"], "loss": loss}),
        ))
    }

    async fn execute(
        &self,
        command: &SchemaCommand,
        refused: &mut Option<CleanupRefusal>,
    ) -> std::result::Result<Value, SchemaCommandError> {
        self.execute_command(command, refused).await?
    }

    async fn execute_command(
        &self,
        command: &SchemaCommand,
        refused: &mut Option<CleanupRefusal>,
    ) -> Result<std::result::Result<Value, SchemaCommandError>> {
        let args = &command.args;
        let access = &self.access;
        let words: Vec<_> = args.argv.iter().map(String::as_str).collect();
        let target = || {
            args.target_id.as_deref().filter(|s| !s.is_empty()).context("target_id is required; use collection list or version list to discover exact names and IDs")
        };
        let option = |key: &str| {
            args.options.get(key).context(format!(
                "options.{key} is required; read help for this command"
            ))
        };
        let text = |key: &str| -> Result<&str> {
            option(key)?
                .as_str()
                .filter(|s| !s.is_empty())
                .context(format!("options.{key} must be a nonempty string"))
        };
        let allowed: &[&str] = match words.as_slice() {
            ["collection", "create"] => &["sdl"],
            ["collection", "update"] => &["patch", "migration"],
            ["view", "create"] => &["query", "sdl"],
            ["migration", "set"] => &["config"],
            ["collection", "list"] => &["scope", "limit"],
            ["collection", "get" | "materialize" | "empty" | "remove"]
            | ["version", "list" | "get" | "activate"]
            | ["view", "list"] => &[],
            _ => bail!("unknown schema command; use RESOURCE VERB [ID] where RESOURCE is collection (list|get|create|update|materialize|empty|remove), version (list|get|activate), view (list|create), migration (set), or batch. Example: {{\"argv\":[\"schema\",\"collection\",\"list\"]}} or {{\"argv\":[\"schema\",\"collection\",\"get\",\"NAME\"]}} (use [\"help\",\"schema\"] or RESOURCE VERB --help for parameters)"),
        };
        let uses_target = !matches!(
            words.as_slice(),
            ["collection" | "view", "list"]
                | ["collection" | "view", "create"]
                | ["migration", "set"]
        );
        for key in args.options.keys() {
            if !allowed.contains(&key.as_str()) {
                if uses_target
                    && args.target_id.is_none()
                    && (allowed.is_empty() || matches!(key.as_str(), "name" | "collection"))
                {
                    bail!(
                        "unknown option {key:?}; accepted options: {allowed:?}. Pass the target name positionally in argv (e.g. [\"schema\", {:?}, {:?}, NAME]) or via options.target_id",
                        words[0],
                        words[1]
                    );
                }
                if words.as_slice() == ["collection", "get"] {
                    bail!(
                        "unknown option {key:?}; schema collection get takes no options (no scope or sdl needed — it returns full fields, directives, and SDL for any app or runtime collection). Call {{\"argv\":[\"schema\",\"collection\",\"get\",{:?}]}} without options",
                        args.target_id.as_deref().unwrap_or("NAME")
                    );
                }
                bail!("unknown option {key:?}; accepted options: {allowed:?}");
            }
        }
        let read = matches!(
            words.as_slice(),
            ["collection" | "version" | "view", "list"] | ["collection" | "version", "get"]
        );
        ensure!(
            !read || (!command.preview && command.digest.is_none()),
            "reads do not use preview or digest"
        );
        ensure!(
            uses_target || args.target_id.is_none(),
            "this command does not accept target_id"
        );
        match words.as_slice() {
            ["collection", "list"] => {
                let include_runtime = match args.options.get("scope") {
                    None => false,
                    Some(scope) if scope == "app" => false,
                    Some(scope) if scope == "all" => true,
                    Some(other) => bail!(
                        "options.scope {other} is not a scope; use \"app\" (default) or \"all\""
                    ),
                };
                let limit = match args.options.get("limit") {
                    None | Some(Value::Null) => None,
                    Some(value) => {
                        let parsed = value
                            .as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .filter(|n| (1..=1000).contains(n))
                            .ok_or_else(|| {
                                anyhow::anyhow!(
                                    "options.limit must be an integer between 1 and 1000"
                                )
                            })?;
                        Some(parsed)
                    }
                };
                let names = access.collection_names().await?;
                let total_all = names.len();
                let mut collections: Vec<String> = names
                    .into_iter()
                    .filter(|name| {
                        lists_collection(
                            include_runtime,
                            gents_store::schema::catalog::is_runtime_collection(name),
                        )
                    })
                    .collect();
                let visible_total = collections.len();
                let truncated = limit.is_some_and(|max| visible_total > max);
                if let Some(max) = limit {
                    collections.truncate(max);
                }
                let mut listed = json!({"collections":collections});
                if truncated {
                    listed["total"] = json!(visible_total);
                    listed["truncated"] = json!(true);
                }
                if visible_total < total_all {
                    listed["runtime_collections_hidden"] = json!(total_all - visible_total);
                    listed["next_call"] = json!({"tool":DB_TOOL_NAME,"args":{"argv":["schema","collection","list"],"options":{"scope":"all"}}});
                }
                return Ok(Ok(listed));
            }
            ["collection", "get"] => {
                let name = target()?;
                let Some(collection) = access.collection_version(name).await? else {
                    return Ok(Err(collection_not_found(access, name).await));
                };
                return Ok(Ok(json!({"collection": collection})));
            }
            ["version", "list"] => {
                let versions = access.collection_versions().await?;
                let values: Vec<_> = versions
                    .into_iter()
                    .filter(|v| {
                        args.target_id
                            .as_ref()
                            .is_none_or(|name| v["Name"].as_str() == Some(name))
                    })
                    .map(|v| json!({"Name":v["Name"],"VersionID":v["VersionID"],"IsActive":v["IsActive"],"PreviousVersion":v["PreviousVersion"]}))
                    .collect();
                return Ok(Ok(json!({"versions":values})));
            }
            ["version", "get"] => {
                return Ok(Ok(
                    json!({"version":find_version(access, target()?).await?}),
                ))
            }
            ["view", "list"] => {
                let versions = access.collection_versions().await?;
                let views: Vec<_> = versions
                    .into_iter()
                    .filter(|v| v["IsActive"].as_bool() == Some(true) && !v["Query"].is_null())
                    .map(|v| {
                        json!({
                            "Name": v["Name"],
                            "VersionID": v["VersionID"],
                            "IsMaterialized": v["IsMaterialized"],
                            "SourceCollection": v["Query"]["Query"]["Name"],
                        })
                    })
                    .collect();
                return Ok(Ok(json!({"views":views})));
            }
            _ => {}
        }
        ensure!(
            !(command.preview && command.digest.is_some()),
            "preview returns a digest; omit options.digest while previewing"
        );
        let mut sdl_warnings = Vec::new();
        let migration = match (words.as_slice(), args.options.get("migration")) {
            (["collection", "update"], Some(migration)) => Some(
                migration::observe(
                    access,
                    &self.node_did,
                    self.home.as_deref(),
                    migration,
                    self.lens_grants_held(),
                )
                .await?,
            ),
            _ => None,
        };
        let before = match words.as_slice() {
            ["collection", "create"] | ["view", "create"] => {
                if words[0] == "view" {
                    text("query")?;
                }
                let parsed = match query::sdl_parse::parse_sdl_with_warnings(text("sdl")?) {
                    Ok(parsed) => parsed,
                    Err(error) => return Ok(Err(SchemaCommandError::Sdl(error.into()))),
                };
                sdl_warnings = parsed
                    .warnings
                    .into_iter()
                    .map(|warning| warning.to_string())
                    .collect();
                let definitions = parsed.collections;
                ensure!(
                    !definitions.is_empty(),
                    "SDL must declare at least one collection"
                );
                let mut existing = Map::new();
                for definition in definitions {
                    ensure_application_collection(&definition.name)?;
                    existing.insert(
                        definition.name.clone(),
                        access
                            .collection_version(&definition.name)
                            .await?
                            .unwrap_or(Value::Null),
                    );
                }
                if words[0] == "view" {
                    if let Err(error) = access.check_schema_view(text("query")?, text("sdl")?).await
                    {
                        return Ok(Err(SchemaCommandError::View(error)));
                    }
                }
                if words[0] == "collection" {
                    if let Err(error) = gents_store::config_client::preview_client_schema_install(
                        access,
                        text("sdl")?,
                        false,
                    )
                    .await
                    {
                        let guidance = match &error {
                            gents_store::config_client::SchemaInstallError::FieldsPending {
                                ..
                            } => "collection create installs new schemas or verifies matching schemas; use collection update to add new fields to an existing schema",
                            gents_store::config_client::SchemaInstallError::Mismatch(mismatch) => {
                                match mismatch.guidance() {
                                    gents_protocol::operations::schema::InstallRefusalGuidance::RecreateOrRenamePolicy => {
                                        "existing collection @policy differs from requested SDL; collection update cannot change @policy (inspect with collection get, match the existing @policy, remove and recreate the collection, or use a new collection name)"
                                    }
                                    gents_protocol::operations::schema::InstallRefusalGuidance::RecreateOrRenameIndexes => {
                                        "existing collection indexes differ from requested SDL; collection update cannot change indexes (inspect with collection get, match the existing indexes, remove and recreate the collection, or use a new collection name)"
                                    }
                                    gents_protocol::operations::schema::InstallRefusalGuidance::RecreateOrRenameBranchable => {
                                        "existing collection @branchable setting differs from requested SDL; collection update cannot change @branchable (inspect with collection get, match the existing setting, remove and recreate the collection, or use a new collection name)"
                                    }
                                    gents_protocol::operations::schema::InstallRefusalGuidance::RecreateOrRenameEmbeddedOnly => {
                                        "existing collection embedded-only setting differs from requested SDL; collection update cannot change embedded-only (inspect with collection get, match the existing setting, remove and recreate the collection, or use a new collection name)"
                                    }
                                    gents_protocol::operations::schema::InstallRefusalGuidance::InspectFieldMismatch => {
                                        "existing collection field definition differs from requested SDL; inspect the live collection with collection get before changing it"
                                    }
                                    gents_protocol::operations::schema::InstallRefusalGuidance::UseCollectionUpdate => {
                                        "collection create installs new schemas or verifies matching schemas; use collection update to evolve an existing schema"
                                    }
                                }
                            }
                            _ => "collection create installs new schemas or verifies matching schemas",
                        };
                        return Err(anyhow::Error::from(error).context(guidance));
                    }
                }
                Value::Object(existing)
            }
            ["collection", "update" | "materialize"] => {
                let name = target()?;
                ensure_application_collection(name)?;
                let Some(current) = access.collection_version(name).await? else {
                    return Ok(Err(collection_not_found(access, name).await));
                };
                if words[1] == "update" {
                    validate_patch(name, option("patch")?)?;
                    if let Err(error @ gents_store::config_client::SchemaViewError::Refused(_)) =
                        access.check_schema_patch(option("patch")?).await
                    {
                        return Ok(Err(SchemaCommandError::ViewChange(error)));
                    }
                }
                current
            }
            ["collection", "empty" | "remove"] => {
                match self.cleanup_target(target()?, words[1] == "remove").await? {
                    CleanupTarget::Ready(before) => before,
                    CleanupTarget::NotFound(error) => return Ok(Err(error)),
                    CleanupTarget::Refused(refusal) => {
                        let message = refusal.to_string();
                        *refused = Some(refusal);
                        bail!(message)
                    }
                }
            }
            ["version", "activate"] => {
                let version = find_version(access, target()?).await?;
                let name = version["Name"]
                    .as_str()
                    .context("version has no collection name")?;
                ensure_application_collection(name)?;
                if let Err(error @ gents_store::config_client::SchemaViewError::Refused(_)) =
                    access.check_schema_activation(target()?).await
                {
                    return Ok(Err(SchemaCommandError::ViewChange(error)));
                }
                json!({"destination":version,"active":access.collection_version(name).await?})
            }
            ["migration", "set"] => {
                let config: defra_node::LensConfig =
                    serde_json::from_value(option("config")?.clone())?;
                ensure!(
                    config.lenses.iter().all(|lens| lens.path.is_none()),
                    "config.Lenses must use inline WASM modules, not file paths"
                );
                ensure!(
                    !config.lenses.is_empty(),
                    "config.Lenses must contain inline WASM modules"
                );
                let source = find_version(access, &config.source_collection_version_id).await?;
                let destination =
                    find_version(access, &config.destination_collection_version_id).await?;
                for v in [&source, &destination] {
                    ensure_application_collection(
                        v["Name"]
                            .as_str()
                            .context("version has no collection name")?,
                    )?;
                }
                json!({"source":source,"destination":destination})
            }
            _ => unreachable!(),
        };
        let intent = args;
        let mut bound = json!({"intent":intent,"before":before});
        if let Some(migration) = &migration {
            bound["migration"] = migration.seen();
        }
        let digest = gents_protocol::digest::sha256_digest(serde_json::to_vec(&bound)?);
        if command.preview {
            let mut preview = json!({"committed":false,"digest":digest,"command":args.argv,"target_id":args.target_id,"before":before,
                "effect":help::effect(&words),
                "validation":"Input shape and observed schema checked. DefraDB validates and authorizes publication when applied; preview is not a transaction.",
                "next_call":{"tool":DB_TOOL_NAME,"args":db_schema_args(&apply_call(args, &digest))}});
            if let Some(migration) = &migration {
                preview["migration"] = migration.seen();
            }
            if !sdl_warnings.is_empty() {
                preview["warnings"] = json!(sdl_warnings);
            }
            if let Some(loss) = preview["before"]
                .as_object_mut()
                .and_then(|before| before.remove("loss"))
            {
                preview["loss"] = loss;
            }
            return Ok(Ok(preview));
        }
        if command.digest.as_deref() != Some(digest.as_str()) {
            return Ok(Err(SchemaCommandError::DigestMismatch));
        }
        let mut next_call = None;
        let result = match words.as_slice() {
            ["collection", "create"] => {
                let plan = gents_store::config_client::preview_client_schema_install(
                    access,
                    text("sdl")?,
                    false,
                )
                .await?;
                let installed = gents_store::config_client::apply_client_schema_install(
                    access,
                    text("sdl")?,
                    &plan.artifact_digest,
                    false,
                )
                .await?;
                let collections: Vec<String> =
                    installed.collection_contracts.keys().cloned().collect();
                let mut receipt = json!({"collections": collections});
                if let Some(write_access) = self.write_access(&collections).await {
                    receipt["write_access"] = write_access;
                }
                receipt
            }
            ["collection", "update"] => {
                let collection_name = target()?.to_owned();
                let mut patch = option("patch")?
                    .as_array()
                    .context("patch must be an array")?
                    .clone();
                patch.insert(0,json!({"op":"test","path":format!("/{collection_name}/VersionID"),"value":before["VersionID"]}));
                match &migration {
                    Some(migration) => {
                        match migration
                            .apply(access, &collection_name, &Value::Array(patch))
                            .await
                        {
                            Ok(()) => {
                                let updated = access.collection_version(&collection_name).await?;
                                let destination_active = updated.as_ref().is_some_and(|version| {
                                    version["IsActive"].as_bool() == Some(true)
                                        && version["VersionID"] != before["VersionID"]
                                });
                                if destination_active {
                                    next_call = Some(json!({
                                        "tool": DB_TOOL_NAME,
                                        "args": {
                                            "argv": [
                                                "schema",
                                                "collection",
                                                "preview",
                                                "materialize",
                                                collection_name,
                                            ],
                                        },
                                    }));
                                }
                                json!({"collection": updated, "migration": migration.seen()})
                            }
                            Err(migration::MigrationApplyError::View(error)) => {
                                return Ok(Err(view_change_failure(error)))
                            }
                            Err(migration::MigrationApplyError::Refused {
                                collection,
                                missing,
                            }) => {
                                return Ok(Err(SchemaCommandError::MigrationPermissionRefused {
                                    collection,
                                    missing,
                                }))
                            }
                            Err(migration::MigrationApplyError::Other(error)) => return Err(error),
                        }
                    }
                    None => match access
                        .patch_collection_schema(&collection_name, &Value::Array(patch))
                        .await
                    {
                        Ok(receipt) => receipt,
                        Err(error) => return Ok(Err(view_change_failure(error))),
                    },
                }
            }
            ["version", "activate"] => {
                if let Err(error) = access.activate_collection_version(target()?).await {
                    return Ok(Err(view_change_failure(error)));
                }
                json!({"version_id":target()?})
            }
            ["migration", "set"] => {
                access
                    .set_schema_migration(serde_json::from_value(option("config")?.clone())?)
                    .await?
            }
            ["view", "create"] => {
                access.add_schema_view(text("query")?, text("sdl")?).await?;
                json!({"created":true})
            }
            ["collection", "materialize"] => {
                json!({"documents_materialized":access.materialize_schema_collection(target()?).await?})
            }
            ["collection", "empty"] => {
                access.truncate_collection(target()?).await?;
                json!({"collection":target()?,"documents_removed":before["loss"]["documents"]})
            }
            ["collection", "remove"] => {
                access.remove_collections(&[target()?.to_owned()]).await?;
                json!({"collection":target()?,"removed":true})
            }
            _ => unreachable!(),
        };
        let mut response = json!({"committed":true,"result":result});
        if let Some(next_call) = next_call {
            response["next_call"] = next_call;
        }
        if !sdl_warnings.is_empty() {
            response["warnings"] = json!(sdl_warnings);
        }
        Ok(Ok(response))
    }
}

async fn find_version(access: &ConfigAccess, id: &str) -> Result<Value> {
    access
        .collection_versions()
        .await?
        .into_iter()
        .find(|v| v["VersionID"].as_str() == Some(id))
        .context("version not found; use version list and copy its VersionID")
}

/// Lean `SchemaCollections.listed`.
fn lists_collection(include_runtime: bool, runtime_managed: bool) -> bool {
    include_runtime || !runtime_managed
}

fn ensure_application_collection(name: &str) -> Result<()> {
    gents_store::graphql::validate_collection_identifier(name)?;
    ensure!(!gents_store::schema::catalog::is_runtime_collection(name), "{name} is a Gents-managed schema; only a Gents release changes it. Use config for its documents");
    Ok(())
}

fn validate_patch(collection: &str, patch: &Value) -> Result<()> {
    let ops = patch
        .as_array()
        .context("options.patch must be an RFC 6902 JSON array")?;
    ensure!(!ops.is_empty(), "options.patch cannot be empty");
    let prefix = format!("/{collection}/");
    for op in ops {
        ensure!(op.is_object(), "every patch operation must be an object");
        ensure!(
            matches!(
                op["op"].as_str(),
                Some("add" | "remove" | "replace" | "test" | "copy" | "move")
            ),
            "patch op must be add, remove, replace, test, copy or move"
        );
        ensure!(
            !matches!(op["op"].as_str(), Some("add" | "replace" | "test"))
                || op.get("value").is_some(),
            "patch add/replace/test requires value (null is allowed)"
        );
        for key in ["path", "from"] {
            if key == "from" && !matches!(op["op"].as_str(), Some("copy" | "move")) {
                continue;
            }
            let path = op[key]
                .as_str()
                .context(format!("patch {key} is required"))?;
            ensure!(path != format!("/{collection}/Name"), "collection renames require a separately reviewed migration; this tool preserves collection names");
            ensure!(path.starts_with(&prefix), "patch {key} must address fields within {prefix}; collection renames/copies require a separately reviewed migration");
        }
    }
    Ok(())
}

impl SchemaTool {
    pub async fn call_schema(
        &self,
        args: SchemaParams,
        context: &gents_loop::tool::ToolCallEnvelope,
    ) -> std::result::Result<String, SchemaError> {
        let request = context
            .runtime()
            .and_then(|runtime| runtime.request_id)
            .unwrap_or_default();
        let help = args.argv.first().is_some_and(|word| word == "help")
            || args
                .argv
                .iter()
                .any(|word| matches!(word.as_str(), "--help" | "-h"));
        let normalized = if help {
            args.argv.clone()
        } else {
            gents_protocol::tool_names::normalize_schema_read_alias(&args.argv)
        };
        let words = normalized
            .iter()
            .filter(|word| !word.starts_with('-') && *word != "preview")
            .cloned()
            .collect::<Vec<_>>();
        self.call_unpointed(args).await.map_err(|error| {
            let path = [DB_TOOL_NAME, "schema"]
                .into_iter()
                .chain(words.iter().map(String::as_str))
                .collect::<Vec<_>>();
            match (!help)
                .then(|| self.skill_pointers.failure(&request, &path))
                .flatten()
            {
                Some(line) => error.with_skill(line),
                None => error,
            }
        })
    }

    async fn call_unpointed(&self, args: SchemaParams) -> std::result::Result<String, SchemaError> {
        if serde_json::to_vec(&args).map_or(true, |v| v.len() > 32 * 1024 * 1024) {
            return Err(SchemaError::refusal(
                "schema call exceeds 32 MiB; submit smaller schemas or modules",
            ));
        }
        if args.argv == ["batch"] {
            if args.target_id.is_some() || args.options.len() != 1 {
                return Err(SchemaError::refusal(
                    "batch accepts only options.operations; each item is a schema command",
                ));
            }
            let operations = args.options.get("operations").and_then(Value::as_array).filter(|ops|!ops.is_empty()&&ops.len()<=64)
                .ok_or_else(||SchemaError::refusal("options.operations must be an array of 1–64 schema calls; nested batches are not supported"))?;
            let mut results = Vec::new();
            for (index, operation) in operations.iter().enumerate() {
                let result = match parse_batch_operation(operation.clone()) {
                    Ok(call) if call.argv != ["batch"] => self.call_one(call).await,
                    Ok(_) => Err(SchemaError::refusal("nested batches are not supported")),
                    Err(error) => Err(SchemaError::refusal(error.to_string())),
                };
                match result {
                    Ok(result) => results.push(json!({"index":index,"ok":true,"result":serde_json::from_str::<Value>(&result).unwrap_or(Value::String(result))})),
                    Err(error) => {
                        let store_unavailable = error.store_unavailable;
                        results.push(json!({"index":index,"ok":false,"error":serde_json::from_str::<Value>(&error.message).unwrap_or(Value::String(error.message))}));
                        return Err(SchemaError {
                            message: json!({"error":format!("batch stopped at item {index}; earlier operations retain their results"),"atomic":false,"results":results,"unattempted":operations.len()-index-1}).to_string(),
                            store_unavailable,
                        });
                    }
                }
            }
            return Ok(json!({"atomic":false,"results":results}).to_string());
        }
        self.call_one(args).await
    }
}

fn parse_batch_operation(operation: Value) -> Result<SchemaParams> {
    let mut params: SchemaParams = serde_json::from_value(operation)?;
    if params.argv.first().is_some_and(|word| word == "schema") {
        params.argv.remove(0);
    }
    if let Some(value) = params.options.remove("target_id") {
        let id = value
            .as_str()
            .context("options.target_id must be a string")?
            .to_owned();
        ensure!(
            params
                .target_id
                .as_ref()
                .is_none_or(|existing| existing == &id),
            "target_id conflicts with options.target_id; supply one ID"
        );
        params.target_id = Some(id);
    }
    Ok(params)
}

pub(crate) fn help_page_for_db(
    words: &[String],
    skill_pointers: &crate::skill_pointer::SkillPointers,
) -> std::result::Result<String, SchemaError> {
    let mut words = words.to_vec();
    if words.len() >= 3 && words.get(1).is_some_and(|word| word == "preview") {
        words.remove(1);
    }
    help::page(&words)
        .map(|page| pointed_page_with(skill_pointers, page, &words))
        .map_err(|error| {
            let mut argv = vec!["help".to_owned(), "schema".to_owned()];
            argv.extend(help::recovery_path(&words));
            schema_error(error, json!({"tool":DB_TOOL_NAME,"args":{"argv":argv}}))
        })
}

impl SchemaTool {
    async fn call_one(&self, mut args: SchemaParams) -> std::result::Result<String, SchemaError> {
        if args
            .argv
            .iter()
            .any(|word| matches!(word.as_str(), "--help" | "-h"))
        {
            args.argv
                .retain(|word| !matches!(word.as_str(), "--help" | "-h"));
            if args.argv.first().is_some_and(|word| word == "help") {
                if args.argv.len() >= 4 && args.argv.get(2).is_some_and(|word| word == "preview") {
                    args.argv.remove(2);
                }
            } else {
                if args.argv.get(1).is_some_and(|word| word == "preview") {
                    args.argv.remove(1);
                }
                args.argv.truncate(2);
                args.argv.insert(0, "help".into());
            }
            args.target_id = None;
            args.options.clear();
        }
        if args.argv.first().is_some_and(|s| s == "help") {
            if args.argv.len() >= 4 && args.argv.get(2).is_some_and(|word| word == "preview") {
                args.argv.remove(2);
            }
            if args.target_id.is_some() || !args.options.is_empty() {
                return Err(schema_error(
                    anyhow::anyhow!("help accepts argv only; use this call to inspect the topic"),
                    json!({"tool":DB_TOOL_NAME,"args":db_schema_args(&args)}),
                ));
            }
            return help_page_for_db(&args.argv[1..], &self.skill_pointers);
        }
        args.argv = gents_protocol::tool_names::normalize_schema_read_alias(&args.argv);
        if let Some((message, next)) = argument_correction(&args) {
            return Err(schema_error(
                anyhow::anyhow!(message),
                json!({"tool":DB_TOOL_NAME,"args":db_schema_args(&next)}),
            ));
        }
        let command = match SchemaCommand::parse(args.clone()) {
            Ok(command) => command,
            Err(error) => return Err(schema_error(error, help_call(&args))),
        };
        let args = &command.args;
        if let Some(value) = args.options.get("preview") {
            if let Some(preview) = value.as_bool().filter(|_| args.argv.len() >= 2) {
                let mut next = args.clone();
                next.options.remove("preview");
                if preview || command.preview {
                    next = preview_call(&next);
                } else if let Some(digest) = &command.digest {
                    next = apply_call(&next, digest);
                }
                return Err(schema_error(anyhow::anyhow!(
                    "preview is a command word, not an option; use RESOURCE preview VERB, then apply the returned next_call"
                ), json!({"tool":DB_TOOL_NAME,"args":db_schema_args(&next)})));
            }
        }
        let mut refused = None;
        match self.execute(&command, &mut refused).await {
            Ok(mut value) => {
                let encoded = if command.preview {
                    let effect = value.as_object_mut().unwrap().remove("effect").unwrap();
                    let next_call = value.as_object_mut().unwrap().remove("next_call").unwrap();
                    let warnings = value.as_object_mut().unwrap().remove("warnings");
                    let loss = value.as_object_mut().unwrap().remove("loss");
                    let mut output =
                        json!({"effect":effect,"next_call":next_call,"metadata":value});
                    if let Some(warnings) = warnings {
                        output["warnings"] = warnings;
                    }
                    if let Some(loss) = loss {
                        output["loss"] = loss;
                    }
                    serde_json::to_string(
                        &gents_session::session::output_render::Ordered::reading_order(
                            output,
                            &["effect", "loss", "warnings", "next_call", "metadata"],
                        ),
                    )
                } else {
                    serde_json::to_string(&value)
                };
                encoded.map_err(|error| SchemaError::refusal(error.to_string()))
            }
            Err(failure) => {
                let recovery = if let Some(refusal) = &refused {
                    refusal.recovery(args)
                } else if let SchemaCommandError::DigestMismatch = failure {
                    json!({"tool":DB_TOOL_NAME,"args":db_schema_args(&preview_call(args))})
                } else if let Some(mismatch) =
                    gents_store::config_client::schema_install_mismatch(failure.chain())
                {
                    json!({"tool":DB_TOOL_NAME,"args":{"argv":["schema","collection","get",mismatch.collection]}})
                } else if let Some(gents_protocol::operations::NextCall::VerbHelp {
                    resource,
                    verb,
                }) = gents_store::config_client::schema_install_refusal(failure.chain())
                    .and_then(|refusal| refusal.recovery())
                {
                    db_schema_help_call(&[resource, verb])
                } else if let SchemaCommandError::MigrationPermissionRefused { missing, .. } =
                    &failure
                {
                    use gents_store::config_client::schema_gate::{
                        required, SchemaCall, SchemaPermission,
                    };
                    let missing_permissions: Vec<&'static str> = missing
                        .iter()
                        .copied()
                        .map(SchemaPermission::as_str)
                        .collect();
                    let required_permissions: Vec<&'static str> =
                        required(SchemaCall::PatchWithMigration)
                            .into_iter()
                            .map(SchemaPermission::as_str)
                            .collect();
                    json!({
                        "missing_permissions": missing_permissions,
                        "required_permissions": required_permissions,
                        "action": "Ask the node administrator to grant the missing node permissions, then retry the update.",
                    })
                } else if let SchemaCommandError::CollectionNotFound { .. } = &failure {
                    json!({"tool":DB_TOOL_NAME,"args":{"argv":["schema","collection","list"]}})
                } else if let SchemaCommandError::View(error) = &failure {
                    view_recovery(error, args)
                } else if let SchemaCommandError::ViewChange(_) = &failure {
                    json!({"tool":DB_TOOL_NAME,"args":{"argv":["help","schema","views"]}})
                } else if let SchemaCommandError::Sdl(_) = failure {
                    sdl_help_call(
                        args,
                        &gents_protocol::error_chain::ErrorChain(&failure).to_string(),
                    )
                } else {
                    help_call(args)
                };
                Err(schema_error(failure.into_anyhow(), recovery))
            }
        }
    }
}

fn help_call(args: &SchemaParams) -> Value {
    let mut path = args.argv.clone();
    if path.get(1).is_some_and(|word| word == "preview") {
        path.remove(1);
    }
    path.truncate(2);
    let mut argv = vec!["help".to_owned(), "schema".to_owned()];
    argv.extend(help::recovery_path(&path));
    json!({"tool":DB_TOOL_NAME,"args":{"argv":argv}})
}

/// The help page that explains an SDL rejection.
///
/// External premise: DefraDB's SDL parser and schema validators report what
/// they rejected only as message text (`no type found`, `relation`,
/// directive names), so the page is chosen from that text.
fn sdl_help_call(args: &SchemaParams, error: &str) -> Value {
    let error = error.to_ascii_lowercase();
    let path = if error.contains("no type found")
        || error.contains("nonnull")
        || error.contains("unknown type")
    {
        "fields types"
    } else if error.contains("relation") || error.contains("primary") {
        "relationships"
    } else {
        let sdl = args
            .options
            .get("sdl")
            .and_then(Value::as_str)
            .unwrap_or("");
        let topics = [
            ("fulltext", "indexes fulltext"),
            ("embedding", "embeddings"),
            ("vector", "indexes vector"),
            ("index", "indexes"),
            ("default", "fields defaults"),
            ("crdt", "fields crdt"),
            ("immutable", "fields immutable"),
            ("constraints", "fields constraints"),
            ("relation", "relationships"),
            ("primary", "relationships"),
            ("policy", "collections policy"),
            ("governed", "collections governed"),
            ("downsample", "collections downsample"),
            ("branchable", "collections branchable"),
        ];
        topics
            .iter()
            .find(|(term, _)| error.contains(term))
            .or_else(|| {
                topics
                    .iter()
                    .find(|(term, _)| sdl.contains(&format!("@{term}")))
            })
            .map(|(_, path)| *path)
            .unwrap_or("fields")
    };
    let mut argv = vec!["help", "schema"];
    argv.extend(path.split_whitespace());
    json!({"tool":DB_TOOL_NAME,"args":{"argv":argv}})
}

fn pointed_page_with(
    skill_pointers: &crate::skill_pointer::SkillPointers,
    page: &str,
    words: &[String],
) -> String {
    let topic = help::resolve(words).unwrap_or_default();
    let path = [DB_TOOL_NAME, "schema"]
        .into_iter()
        .chain(topic.iter().map(String::as_str))
        .collect::<Vec<_>>();
    match skill_pointers.help(&path).filter(|_| !topic.is_empty()) {
        Some(line) => format!("{page}\n{line}"),
        None => page.to_owned(),
    }
}

impl SchemaError {
    fn with_skill(self, line: String) -> Self {
        let Ok(mut failure) = serde_json::from_str::<Value>(&self.message) else {
            return self;
        };
        failure["skill"] = Value::String(line);
        match serde_json::to_string(
            &gents_session::session::output_render::Ordered::reading_order(
                failure,
                &["error", "skill"],
            ),
        ) {
            Ok(message) => Self {
                message,
                store_unavailable: self.store_unavailable,
            },
            Err(_) => self,
        }
    }
}

fn schema_error(error: anyhow::Error, recovery: Value) -> SchemaError {
    let store_unavailable =
        gents_store::config_client::is_transient_store_failure_in(error.as_ref());
    SchemaError {
        message: json!({"error":format!("{error:#}"),"recovery":recovery}).to_string(),
        store_unavailable,
    }
}
