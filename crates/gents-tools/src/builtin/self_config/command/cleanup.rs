use super::*;
use chrono::Utc;
use gents_documents::operations::delete;
use gents_documents::source_workspace::{
    delete_workspace_checked, workspace_delete_digest, SourceWorkspaceError, StoredWorkspace,
};
use gents_protocol::file_changes::content_hash;
use gents_protocol::operations::document::{
    DocumentDeleteError, DocumentDeletePreview, OperationActor,
};
use gents_session::session::output_render::ordered;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CleanupTarget {
    Document(SelfConfigTarget),
    Source,
}

impl CleanupTarget {
    pub(super) fn collection_name(self) -> &'static str {
        match self {
            Self::Document(target) => target.collection_name(),
            Self::Source => "SourceWorkspace",
        }
    }
}

struct PlannedSource {
    resource: String,
    id: String,
    workspace: StoredWorkspace,
    content_digest: String,
}

impl ConfigCommandTool {
    pub(super) async fn cleanup(&self, argv: &[String]) -> Result<String> {
        let verb = argv
            .first()
            .map(String::as_str)
            .context("cleanup requires preview or remove; see [\"help\",\"cleanup\"]")?;
        anyhow::ensure!(
            matches!(verb, "preview" | "remove"),
            "unknown cleanup command {verb:?}; accepted: preview, remove"
        );
        if verb == "preview" {
            anyhow::ensure!(
                self.preview,
                "cleanup preview is not granted for this agent"
            );
        }
        let parsed = ParsedArgs::parse(&argv[1..])?;
        anyhow::ensure!(
            parsed.positionals.is_empty() && parsed.switches.is_empty(),
            "cleanup accepts only repeated --target RESOURCE=ID"
        );
        for option in parsed.options.keys() {
            anyhow::ensure!(
                matches!(option.as_str(), "target" | "digest"),
                "unknown cleanup option --{option}; accepted: --target RESOURCE=ID, --digest SHA256"
            );
        }
        let expected_digest = parsed.one("digest")?.map(ToOwned::to_owned);
        if verb == "preview" {
            anyhow::ensure!(
                expected_digest.is_none(),
                "cleanup preview does not accept --digest; it returns the digest to authorize remove"
            );
        } else {
            anyhow::ensure!(
                expected_digest.is_some(),
                "cleanup remove requires --digest from cleanup preview"
            );
        }
        let values = parsed
            .options
            .get("target")
            .context("cleanup requires at least one --target RESOURCE=ID")?;
        let mut doc_targets = Vec::new();
        let mut source_targets = Vec::new();
        let mut seen = BTreeSet::new();
        for value in values {
            let (resource, id) = value
                .split_once('=')
                .context("--target must be RESOURCE=ID")?;
            anyhow::ensure!(
                !id.trim().is_empty(),
                "cleanup target {resource:?} requires a non-empty ID"
            );
            let target = cleanup_target(resource)?;
            let id = if target == CleanupTarget::Document(SelfConfigTarget::Agent) {
                self.resolve_agent_did(id).await?
            } else {
                id.to_owned()
            };
            if !cleanup_target_granted(&self.categories, target) {
                match target {
                    CleanupTarget::Document(
                        SelfConfigTarget::Agent | SelfConfigTarget::AgentContext,
                    ) => {
                        anyhow::bail!(
                            "{resource} cleanup requires the agent catalog grant (category node)"
                        );
                    }
                    CleanupTarget::Document(doc) => {
                        self.ensure_resource(match doc.category() {
                            "mcp_service" => "mcp-service",
                            category => category,
                        })?;
                    }
                    CleanupTarget::Source => {
                        self.ensure_resource("tools")?;
                    }
                }
            }
            anyhow::ensure!(
                seen.insert((target.collection_name(), id.clone())),
                "duplicate cleanup target {resource}={id}"
            );
            match target {
                CleanupTarget::Document(doc) => doc_targets.push((resource.to_owned(), doc, id)),
                CleanupTarget::Source => source_targets.push((resource.to_owned(), id)),
            }
        }
        doc_targets.sort_by(|left, right| {
            (left.1.collection_name(), left.2.as_str())
                .cmp(&(right.1.collection_name(), right.2.as_str()))
        });
        source_targets.sort_by(|left, right| left.1.cmp(&right.1));

        let preview = verb == "preview";
        if source_targets.is_empty() {
            return self
                .cleanup_documents(&doc_targets, preview, expected_digest.as_deref())
                .await;
        }
        self.cleanup_with_sources(
            &doc_targets,
            &source_targets,
            preview,
            expected_digest.as_deref(),
        )
        .await
    }

    async fn cleanup_documents(
        &self,
        targets: &[(String, SelfConfigTarget, String)],
        preview: bool,
        expected_digest: Option<&str>,
    ) -> Result<String> {
        let owner = self.node_did.clone();
        let removals = targets
            .iter()
            .map(|(_, target, id)| (target.collection(), id.clone()))
            .collect::<Vec<_>>();
        if !preview {
            self.execution.enter_mutation();
        }
        let access = self.core.access()?;
        let policy = gents_inference::resolved::ProviderProfilePolicy;
        let receipt = if preview {
            match delete::preview_delete(
                &access,
                "self_config.cleanup_preview",
                &owner,
                &removals,
                OperationActor::Agent,
                &policy,
            )
            .await
            .map_err(|error| delete_failure(error, targets))?
            {
                DocumentDeletePreview::Admitted(receipt) => receipt,
                DocumentDeletePreview::Refused { refusal, error } => {
                    let guidance = delete_guidance(&error, targets);
                    return ordered! {
                        "admitted": false,
                        "committed": false,
                        "refusal": refusal.as_str(),
                        "message": guidance.message,
                        "next_call": guidance.next_call,
                    }
                    .pretty();
                }
            }
        } else {
            delete::delete(
                &access,
                "self_config.cleanup_remove",
                &owner,
                &removals,
                OperationActor::Agent,
                expected_digest,
                &policy,
            )
            .await
            .map_err(|error| delete_failure(error, targets))?
        };
        let receipt_targets = receipt
            .targets
            .iter()
            .zip(targets)
            .map(|(deleted, (resource, _, _))| {
                json!({
                    "resource": resource,
                    "collection": deleted.collection,
                    "id": deleted.id,
                    "content_digest": deleted.content_digest,
                })
            })
            .collect::<Vec<_>>();
        let repeat_targets = targets
            .iter()
            .map(|(resource, _, id)| format!("{resource}={id}"))
            .collect::<Vec<_>>();
        self.render_cleanup_receipt(
            preview,
            receipt_targets,
            receipt.plan_digest,
            repeat_targets,
        )
    }

    async fn cleanup_with_sources(
        &self,
        doc_targets: &[(String, SelfConfigTarget, String)],
        source_targets: &[(String, String)],
        preview: bool,
        expected_digest: Option<&str>,
    ) -> Result<String> {
        let access = self.core.access()?;
        let owner = self.node_did.clone();
        let policy = gents_inference::resolved::ProviderProfilePolicy;
        let doc_preview = if doc_targets.is_empty() {
            None
        } else {
            let removals = doc_targets
                .iter()
                .map(|(_, target, id)| (target.collection(), id.clone()))
                .collect::<Vec<_>>();
            match delete::preview_delete(
                &access,
                "self_config.cleanup_preview",
                &owner,
                &removals,
                OperationActor::Agent,
                &policy,
            )
            .await
            .map_err(|error| delete_failure(error, doc_targets))?
            {
                DocumentDeletePreview::Admitted(receipt) => Some(receipt),
                DocumentDeletePreview::Refused { refusal, error } => {
                    let guidance = delete_guidance(&error, doc_targets);
                    return ordered! {
                        "admitted": false,
                        "committed": false,
                        "refusal": refusal.as_str(),
                        "message": guidance.message,
                        "next_call": guidance.next_call,
                    }
                    .pretty();
                }
            }
        };
        let mut planned_sources = Vec::with_capacity(source_targets.len());
        for (resource, id) in source_targets {
            let workspace = self.source_workspace(id).await?;
            let tree = self.source_tree(&workspace).await?;
            let content_digest = workspace_delete_digest(&workspace.doc_id, &tree);
            planned_sources.push(PlannedSource {
                resource: resource.clone(),
                id: id.clone(),
                workspace,
                content_digest,
            });
        }
        let plan_digest = combined_cleanup_digest(
            doc_preview
                .as_ref()
                .map(|receipt| receipt.plan_digest.as_str()),
            &planned_sources,
        );
        let mut receipt_targets = Vec::new();
        if let Some(receipt) = &doc_preview {
            for (deleted, (resource, _, _)) in receipt.targets.iter().zip(doc_targets) {
                receipt_targets.push(json!({
                    "resource": resource,
                    "collection": deleted.collection,
                    "id": deleted.id,
                    "content_digest": deleted.content_digest,
                }));
            }
        }
        for source in &planned_sources {
            receipt_targets.push(json!({
                "resource": source.resource,
                "collection": "SourceWorkspace",
                "id": source.id,
                "content_digest": source.content_digest,
            }));
        }
        let repeat_targets = doc_targets
            .iter()
            .map(|(resource, _, id)| format!("{resource}={id}"))
            .chain(
                planned_sources
                    .iter()
                    .map(|source| format!("{}={}", source.resource, source.id)),
            )
            .collect::<Vec<_>>();
        if preview {
            return self.render_cleanup_receipt(true, receipt_targets, plan_digest, repeat_targets);
        }
        if expected_digest != Some(plan_digest.as_str()) {
            return Err(CommandGuidance {
                message: "cleanup target set changed after preview; run cleanup preview again before removing.".to_owned(),
                next_call: json!({
                    "argv": ["cleanup", "preview"],
                    "options": {"target": repeat_targets},
                }),
            }
            .into());
        }
        self.execution.enter_mutation();
        if let Some(receipt) = &doc_preview {
            let removals = doc_targets
                .iter()
                .map(|(_, target, id)| (target.collection(), id.clone()))
                .collect::<Vec<_>>();
            delete::delete(
                &access,
                "self_config.cleanup_remove",
                &owner,
                &removals,
                OperationActor::Agent,
                Some(receipt.plan_digest.as_str()),
                &policy,
            )
            .await
            .map_err(|error| delete_failure(error, doc_targets))?;
        }
        for source in &planned_sources {
            let digest = delete_workspace_checked(
                &access,
                &source.workspace.doc_id,
                &source.content_digest,
                Utc::now(),
            )
            .await
            .map_err(|error| match error {
                SourceWorkspaceError::DeleteDigestMismatch { .. } => CommandGuidance {
                    message: format!(
                        "source {} changed after cleanup preview; run cleanup preview again before removing.",
                        source.id
                    ),
                    next_call: json!({
                        "argv": ["cleanup", "preview"],
                        "options": {"target": repeat_targets},
                    }),
                }
                .into(),
                other => anyhow::Error::new(other),
            })?;
            let _ = self
                .source_retired(&source.workspace, digest.unwrap_or_default())
                .await;
        }
        self.render_cleanup_receipt(false, receipt_targets, plan_digest, repeat_targets)
    }

    fn render_cleanup_receipt(
        &self,
        preview: bool,
        receipt_targets: Vec<Value>,
        plan_digest: String,
        repeat_targets: Vec<String>,
    ) -> Result<String> {
        ordered! {
            "committed": !preview,
            "operation": if preview { "preview cleanup" } else { "cleanup" },
            "targets": receipt_targets,
            "effect": if preview {
                "No documents were changed. Repeat the same exact targets and plan digest with cleanup remove to revalidate and apply atomically."
            } else {
                "The exact target set was removed atomically after retained-reference validation."
            },
            "apply_with": preview.then(|| json!({
                "argv_prefix": ["cleanup", "remove", "--digest", plan_digest],
                "repeat_targets": repeat_targets,
            })),
            "plan_digest": plan_digest,
            "owner": self.node_did,
        }
        .pretty()
    }
}

fn combined_cleanup_digest(doc_digest: Option<&str>, sources: &[PlannedSource]) -> String {
    let items: Vec<Value> = sources
        .iter()
        .map(|source| json!(["SourceWorkspace", source.id, source.content_digest]))
        .collect();
    let payload = json!({"documents": doc_digest, "sources": items});
    content_hash(payload.to_string().as_bytes())
}

fn delete_guidance(
    error: &DocumentDeleteError,
    targets: &[(String, SelfConfigTarget, String)],
) -> CommandGuidance {
    let message = match error {
        DocumentDeleteError::StillReferenced {
            target, target_id, ..
        } => format!(
            "Deletion would leave a broken reference to {target} {target_id:?}. Update the referring document to remove or redirect the reference, then retry deletion. Cause: {error}"
        ),
        error => gents_protocol::error_chain::ErrorChain(error).to_string(),
    };
    let requested = |collection: &str| {
        targets
            .iter()
            .find(|(_, target, _)| target.collection().graphql_type() == collection)
            .map(|(resource, _, _)| resource.as_str())
    };
    let next_call = match error {
        DocumentDeleteError::TargetMissing { collection, .. } => {
            requested(collection).map(|resource| json!({"argv":[resource,"list"]}))
        }
        DocumentDeleteError::StillReferenced { collection, id, .. } => HELP_INDEX
            .iter()
            .find(|(resource, _)| {
                matches!(
                    cleanup_target(resource),
                    Ok(CleanupTarget::Document(target))
                        if target.collection().graphql_type() == *collection
                )
            })
            .map(|(resource, _)| json!({"argv":[resource,"get"],"target_id":id})),
        _ => None,
    }
    .unwrap_or_else(|| json!({"argv":["help","cleanup"]}));
    CommandGuidance { message, next_call }
}

fn delete_failure(
    error: DocumentDeleteError,
    targets: &[(String, SelfConfigTarget, String)],
) -> anyhow::Error {
    match error {
        DocumentDeleteError::Passthrough(error) => anyhow::anyhow!(error),
        error => delete_guidance(&error, targets).into(),
    }
}

pub(super) const CLEANUP_TARGET_NAMES: &[&str] = &[
    "agent",
    "context",
    "tools",
    "agent-target",
    "profile",
    "sampling",
    "execution",
    "retry-policy",
    "compaction",
    "backend",
    "mcp-service",
    "task",
    "schedule",
    "trigger",
    "event-source",
    "datastore",
    "skill",
    "page",
    "source",
];

pub(super) fn cleanup_target_granted(categories: &BTreeSet<String>, target: CleanupTarget) -> bool {
    match target {
        CleanupTarget::Document(SelfConfigTarget::Agent | SelfConfigTarget::AgentContext) => {
            categories.contains("node")
        }
        CleanupTarget::Document(doc) => categories.contains(doc.category()),
        CleanupTarget::Source => categories.contains("tools"),
    }
}

pub(super) fn cleanup_target(name: &str) -> Result<CleanupTarget> {
    Ok(match name {
        "agent" => CleanupTarget::Document(SelfConfigTarget::Agent),
        "context" => CleanupTarget::Document(SelfConfigTarget::AgentContext),
        "tools" => CleanupTarget::Document(SelfConfigTarget::Tools),
        "agent-target" => CleanupTarget::Document(SelfConfigTarget::AgentTarget),
        "profile" => CleanupTarget::Document(SelfConfigTarget::InferenceProfile),
        "sampling" => CleanupTarget::Document(SelfConfigTarget::InferenceSampling),
        "execution" => CleanupTarget::Document(SelfConfigTarget::InferenceExecution),
        "retry-policy" => CleanupTarget::Document(SelfConfigTarget::InferenceRetryPolicy),
        "compaction" => CleanupTarget::Document(SelfConfigTarget::Compaction),
        "backend" => CleanupTarget::Document(SelfConfigTarget::InferenceBackend),
        "mcp-service" => CleanupTarget::Document(SelfConfigTarget::ToolServiceRegistry),
        "task" => CleanupTarget::Document(SelfConfigTarget::Task),
        "schedule" => CleanupTarget::Document(SelfConfigTarget::Schedule),
        "trigger" => CleanupTarget::Document(SelfConfigTarget::Trigger),
        "event-source" => CleanupTarget::Document(SelfConfigTarget::EventSource),
        "datastore" => CleanupTarget::Document(SelfConfigTarget::DatastoreToolSurface),
        "skill" => CleanupTarget::Document(SelfConfigTarget::Skill),
        "page" => CleanupTarget::Document(SelfConfigTarget::Page),
        "source" => CleanupTarget::Source,
        other => bail!("unknown cleanup resource {other:?}; see [\"help\",\"cleanup\"]"),
    })
}
