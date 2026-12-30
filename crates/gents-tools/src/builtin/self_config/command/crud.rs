use super::*;
use gents_session::session::output_render::{ordered, Ordered};

pub(super) fn resource_target(resource: &str) -> Option<SelfConfigTarget> {
    match cleanup_target(resource).ok()? {
        cleanup::CleanupTarget::Document(target) => Some(target),
        cleanup::CleanupTarget::Source => None,
    }
}

impl ConfigCommandTool {
    pub(super) async fn crud(&self, argv: &[String]) -> Result<Option<String>> {
        let Some(resource) = argv.first().map(String::as_str) else {
            return Ok(None);
        };
        let Some(target) = resource_target(resource) else {
            return Ok(None);
        };
        let preview = argv.get(1).is_some_and(|word| word == "preview");
        let offset = if preview { 2 } else { 1 };
        let Some(verb) = argv.get(offset).map(String::as_str) else {
            return Ok(None);
        };
        let args = &argv[offset + 1..];
        let exact = args.first().is_some_and(|word| !word.starts_with('-'));
        if verb == "delete" {
            let id = required_resource_id(args.first(), "document ID")?;
            let parsed = ParsedArgs::parse(&args[1..])?;
            if !preview && parsed.one("digest")?.is_none() {
                return Err(CommandGuidance {
                    message: format!("{resource} delete requires options.digest from preview delete; review that result before applying its returned delete call"),
                    next_call: json!({"argv":[resource,"preview","delete"],"target_id":id}),
                }.into());
            }
            let mut cleanup = vec![
                if preview { "preview" } else { "remove" }.into(),
                "--target".into(),
                format!("{resource}={id}"),
            ];
            cleanup.extend_from_slice(&args[1..]);
            let answer = self.cleanup(&cleanup).await?;
            let mut receipt: Value = serde_json::from_str(&answer)?;
            if receipt["admitted"] == json!(false) {
                return Ok(Some(answer));
            }
            receipt["operation"] = json!(if preview { "preview delete" } else { "delete" });
            if preview {
                receipt["effect"] = json!("No documents changed. Use the returned delete call; it rechecks content and references before committing.");
                receipt["apply_with"] = json!({"argv":[resource,"delete"],"target_id":id,"options":{"digest":receipt["plan_digest"]}});
            }
            return Ordered::reading_order(
                receipt,
                &[
                    "committed",
                    "operation",
                    "targets",
                    "effect",
                    "apply_with",
                    "plan_digest",
                    "owner",
                ],
            )
            .pretty()
            .map(Some);
        }
        if target == SelfConfigTarget::Agent {
            if verb == "update" {
                let mut old = if preview {
                    vec!["preview".into(), "edit".into()]
                } else {
                    vec!["edit".into()]
                };
                old.extend_from_slice(args);
                return self.agent(&old).await.map(Some);
            }
            return Ok(None);
        }
        let standalone = matches!(
            resource,
            "context"
                | "sampling"
                | "retry-policy"
                | "compaction"
                | "task"
                | "trigger"
                | "schedule"
                | "event-source"
                | "execution"
                | "agent-target"
                | "page"
        );
        let handled = match verb {
            "list" | "update" => true,
            "get" | "edit" => standalone,
            "create" => {
                standalone
                    || matches!(resource, "tools" | "skill" | "mcp-service")
                    || resource == "backend" && exact && args.iter().any(|arg| arg == "--set")
            }
            _ => false,
        };
        if !handled {
            return Ok(None);
        }
        if verb == "create" && !exact {
            bail!("{resource} create requires a new document ID in target_id or after create in argv; fields go in set");
        }
        if !exact
            && (verb == "update" && matches!(resource, "context" | "tools")
                || verb == "get" && resource == "context")
        {
            if resource != "context" {
                self.ensure_resource(target.category())?;
            }
        } else {
            self.ensure_crud_resource(target)?;
        }
        if verb == "list" {
            anyhow::ensure!(!preview, "list is read-only; omit preview");
            let parsed = ParsedArgs::parse(args)?;
            anyhow::ensure!(
                parsed.positionals.is_empty()
                    && parsed.switches.is_empty()
                    && parsed
                        .options
                        .keys()
                        .all(|key| matches!(key.as_str(), "limit" | "cursor")),
                "{resource} list accepts only options.limit and options.cursor"
            );
            return self
                .inference_inventory(target, parse_limit(&parsed)?, parsed.one("cursor")?)
                .await
                .map(Some);
        }
        if verb == "get" && !exact && resource == "context" {
            anyhow::ensure!(!preview, "get is read-only; omit preview");
            let mut bound = vec!["get".into()];
            bound.extend_from_slice(args);
            return self.agent_context(&bound).await.map(Some);
        }
        if verb == "get" {
            anyhow::ensure!(
                !preview && args.len() == 1,
                "{resource} get requires target_id or one document ID after get in argv; use {resource} list to discover IDs"
            );
            return self.exact_read(target, &args[0]).await.map(Some);
        }
        if !exact
            && matches!(resource, "tools" | "context" | "profile" | "backend")
            && verb == "update"
        {
            let mut old = vec![if preview { "preview" } else { "edit" }.into()];
            old.extend_from_slice(args);
            return match resource {
                "context" => self.agent_context(&old).await,
                "tools" => self.bound_document(resource, &old).await,
                "profile" => self.profile(&old).await,
                "backend" => self.backend(&old).await,
                _ => unreachable!(),
            }
            .map(Some);
        }
        let id = required_resource_id(args.first(), "document ID")?.clone();
        let create = verb == "create";
        let (agent, rest) = extract_agent_target(&args[1..])?;
        let (allow_drop, rest) = extract_allow_drop(&rest)?;
        anyhow::ensure!(
            allow_drop.is_empty() || target == SelfConfigTarget::Tools,
            "allow_drop applies only to tools"
        );
        let (shared_ack, rest) = extract_shared(&rest)?;
        anyhow::ensure!(
            !shared_ack
                || matches!(
                    target,
                    SelfConfigTarget::AgentContext | SelfConfigTarget::Tools
                ),
            "shared applies only to a Context or Tools"
        );
        let (current_session, rest) = extract_current_session(&rest)?;
        anyhow::ensure!(
            !current_session || target == SelfConfigTarget::Trigger,
            "session applies only to a trigger"
        );
        let mut patch = if (create || current_session) && rest.is_empty() {
            Vec::new()
        } else if target == SelfConfigTarget::DatastoreToolSurface {
            datastore::surface_patch(&rest)?
        } else {
            parse_patch(&rest, target)?
        };
        if target == SelfConfigTarget::AgentTarget {
            if create && !patch.iter().any(|(field, _)| field == "target_node_did") {
                patch.push(("target_node_did".into(), Some(json!(self.node_did))));
            }
            self.resolve_target_agent(&id, &mut patch).await?;
        }
        if matches!(
            target,
            SelfConfigTarget::Skill | SelfConfigTarget::ToolServiceRegistry
        ) {
            anyhow::ensure!(agent.is_none(), "{resource} with an exact ID does not accept options.agent; the ID identifies the document");
            anyhow::ensure!(!shared_ack, "shared applies only to a Context or Tools");
            let mode = if create {
                gents_protocol::operations::document::WriteMode::Create
            } else {
                gents_protocol::operations::document::WriteMode::Update
            };
            return self
                .document_write(target, &id, mode, patch, preview)
                .await
                .map(Some);
        }
        let mut core = if matches!(
            target,
            SelfConfigTarget::Task
                | SelfConfigTarget::Trigger
                | SelfConfigTarget::Schedule
                | SelfConfigTarget::EventSource
        ) {
            self.automation_core(target, &id, create, agent.as_deref(), &patch)
                .await?
        } else {
            anyhow::ensure!(agent.is_none(), "{resource} with an exact ID does not accept options.agent; the ID identifies the document");
            self.core.clone()
        };
        self.write_trigger_destination(current_session, &core, &mut patch)?;
        let contextual = matches!(
            target,
            SelfConfigTarget::AgentContext | SelfConfigTarget::Tools
        );
        let guidance_inputs = (contextual && !create).then(|| (patch.clone(), allow_drop.clone()));
        let mut bound = false;
        if contextual && !create {
            if let Some(agent) = self.document_agent(target, &id, shared_ack).await? {
                core = self
                    .target_core(Some(&agent), Some(target.category()))
                    .await?;
                bound = true;
            }
        }
        let is_node_tier = self.caller_is_node_tier().await?;
        let mut request = match target {
            SelfConfigTarget::Tools => refuse_unadmitted_tools_save(
                tools_request(&core, patch),
                core.held_grants().clone(),
                self.holds_catalog_grant(),
                is_node_tier,
                allow_drop,
                !bound || core.is_foreign_target(),
                {
                    let plugins = self.plugins.clone();
                    move |plugin: &str| plugins.installed_record(plugin).map(|_| ())
                },
            ),
            SelfConfigTarget::InferenceBackend if create => {
                let mut request = local_backend_create_request(
                    self.node_did.clone(),
                    id.clone(),
                    String::new(),
                    None,
                    None,
                );
                request.patch.extend(patch);
                request
            }
            SelfConfigTarget::InferenceBackend => backend_request(patch),
            SelfConfigTarget::Task
            | SelfConfigTarget::Trigger
            | SelfConfigTarget::Schedule
            | SelfConfigTarget::EventSource => automation_request(&core, target, id.clone(), patch),
            _ => ApplyRequest::new(target, patch),
        };
        if contextual {
            request.shared_ack = shared_ack;
            if bound {
                request = protect_working_agent(request, shared_ack, self.holds_catalog_grant());
            }
            let validate = request.validate;
            let expected_id = id.clone();
            let invoking_agent = self.core.agent_did().to_owned();
            request.validate = Box::new(move |txn, anchor, stored, merged| {
                let validation = validate(txn, anchor, stored, merged);
                let id = expected_id.clone();
                let invoking_agent = invoking_agent.clone();
                Box::pin(async move {
                    if !create {
                        if bound {
                            anyhow::ensure!(anchor.ref_id(target.unique_field()).as_deref() == Some(id.as_str()), "document binding changed; get the agent again before updating {id:?}");
                        } else {
                            let owner = anchor
                                .doc
                                .get("node_did")
                                .and_then(Value::as_str)
                                .context("missing owner")?;
                            anyhow::ensure!(
                                document_agent_in_txn(txn, target, owner, &id, true, &invoking_agent)
                                    .await?
                                    .is_none(),
                                "document {id:?} was selected during this call; retry the update against its current agent"
                            );
                        }
                    }
                    validation.await
                })
            });
            request.guard_selected_chain = bound;
        }
        if target == SelfConfigTarget::InferenceBackend {
            let guard = request.guard;
            let guarded_id = id.clone();
            request.guard = Box::new(move |anchor, stored, merged| {
                if anchor.ref_id("backend_id").as_deref() == Some(guarded_id.as_str()) {
                    guard(anchor, stored, merged)
                } else {
                    Ok(())
                }
            });
        }
        request.allow_create = create;
        request.require_create = create;
        let unique = id.clone();
        request.resolve_unique = Box::new(move |_| Ok(unique.clone()));
        if !matches!(
            target,
            SelfConfigTarget::Task
                | SelfConfigTarget::Trigger
                | SelfConfigTarget::Schedule
                | SelfConfigTarget::EventSource
        ) {
            let owner = self.node_did.clone();
            request.on_create = Box::new(move |id, doc| {
                doc.insert(target.unique_field().into(), json!(id));
                doc.insert("node_did".into(), json!(owner));
                Ok(())
            });
        }
        match self
            .patch(&core, if preview { "preview" } else { "edit" }, request)
            .await
        {
            Ok(text) => {
                if target == SelfConfigTarget::Task && create && agent.is_none() {
                    if let Ok(mut receipt) =
                        serde_json::from_str::<serde_json::Map<String, Value>>(&text)
                    {
                        receipt
                            .entry("note".to_owned())
                            .or_insert_with(|| {
                                json!("options.agent was omitted, so this task runs as you; pass options.agent to bind a dedicated agent instead (agent_did cannot be changed after creation)")
                            });
                        if let Ok(rendered) = serde_json::to_string_pretty(&receipt) {
                            return Ok(Some(rendered));
                        }
                    }
                }
                Ok(Some(text))
            }
            Err(error) => {
                if let Some((patch_for_guidance, allow_drop_for_guidance)) = guidance_inputs {
                    if ops::MissingConfigDocument::in_error(&error).is_some() {
                        if let Some(candidate) = self.owned_suffixed_agent_doc(target, &id).await? {
                            let next_verb = if verb == "edit" { "update" } else { verb };
                            let next_argv = if preview {
                                vec![resource, "preview", next_verb]
                            } else {
                                vec![resource, next_verb]
                            };
                            let mut call = serde_json::Map::new();
                            call.insert("argv".into(), json!(next_argv));
                            call.insert("target_id".into(), json!(candidate));
                            let mut set = serde_json::Map::new();
                            let mut clear = Vec::new();
                            for (field, value) in patch_for_guidance {
                                match value {
                                    Some(value) => {
                                        set.insert(field, value);
                                    }
                                    None => clear.push(field),
                                }
                            }
                            if !set.is_empty() {
                                call.insert("set".into(), Value::Object(set));
                            }
                            if !clear.is_empty() {
                                call.insert("clear".into(), json!(clear));
                            }
                            let mut options = serde_json::Map::new();
                            if !allow_drop_for_guidance.is_empty() {
                                options.insert(
                                    "allow_drop".into(),
                                    json!(allow_drop_for_guidance.into_iter().collect::<Vec<_>>()),
                                );
                            }
                            if shared_ack {
                                options.insert("shared".into(), json!("acknowledge"));
                            }
                            if !options.is_empty() {
                                call.insert("options".into(), Value::Object(options));
                            }
                            return Err(Self::bare_agent_did_guidance(
                                target,
                                &id,
                                &candidate,
                                Value::Object(call),
                            )
                            .into());
                        }
                    }
                }
                Err(error)
            }
        }
    }

    async fn automation_core(
        &self,
        target: SelfConfigTarget,
        id: &str,
        create: bool,
        agent: Option<&str>,
        patch: &SelfConfigPatch,
    ) -> Result<SelfConfigCore> {
        if agent.is_some()
            || !matches!(target, SelfConfigTarget::Task | SelfConfigTarget::Trigger)
            || target == SelfConfigTarget::Task && create
        {
            return self.target_core(agent, Some(target.category())).await;
        }
        let owner = &self.node_did;
        let task = gents_store::config_client::ConfigAccess::transact_local_readonly(
            &self.node,
            Some(self.core.identity()?),
            "self_config.automation_owner",
            |txn| {
                Box::pin(async move {
                    if target == SelfConfigTarget::Task {
                        return ops::read_owned_doc(txn, target, owner, id).await;
                    }
                    let stored = if create {
                        None
                    } else {
                        ops::read_owned_doc(txn, target, owner, id).await?
                    };
                    let task_id = if create {
                        patch
                            .iter()
                            .rev()
                            .find(|(field, _)| field == "task_id")
                            .and_then(|(_, value)| value.as_ref())
                            .and_then(Value::as_str)
                    } else {
                        stored
                            .as_ref()
                            .and_then(|(_, doc)| doc.get("task_id"))
                            .and_then(Value::as_str)
                    };
                    match task_id {
                        Some(task_id) => {
                            ops::read_owned_doc(txn, SelfConfigTarget::Task, owner, task_id).await
                        }
                        None => Ok(None),
                    }
                })
            },
        )
        .await?;
        let agent = task
            .as_ref()
            .and_then(|(_, doc)| doc.get("agent_did"))
            .and_then(Value::as_str);
        self.target_core(agent, Some(target.category())).await
    }

    fn ensure_crud_resource(&self, target: SelfConfigTarget) -> Result<()> {
        if target == SelfConfigTarget::AgentTarget && self.tenant_bounded {
            bail!(
                "agent-target is forbidden by the tenant tool ceiling; enabled resources: {}",
                self.enabled_resources().join(", ")
            );
        }
        if matches!(
            target,
            SelfConfigTarget::AgentContext | SelfConfigTarget::Tools
        ) {
            anyhow::ensure!(
                self.holds_catalog_grant(),
                "exact-ID context/tools operations require the agent catalog grant; use options.agent to edit your selected configuration"
            );
        }
        if target == SelfConfigTarget::AgentContext {
            return Ok(());
        }
        self.ensure_resource(match target.category() {
            "mcp_service" => "mcp-service",
            other => other,
        })
    }

    async fn document_agent(
        &self,
        target: SelfConfigTarget,
        id: &str,
        acknowledged: bool,
    ) -> Result<Option<String>> {
        let owner = &self.node_did;
        gents_store::config_client::ConfigAccess::transact_local_readonly(
            &self.node,
            Some(self.core.identity()?),
            "self_config.document_agent",
            |txn| {
                let invoking_agent = self.core.agent_did().to_owned();
                Box::pin(async move {
                    document_agent_in_txn(txn, target, owner, id, acknowledged, &invoking_agent)
                        .await
                })
            },
        )
        .await
    }

    pub(super) async fn batch(&self, argv: &[String]) -> Result<String> {
        anyhow::ensure!(
            self.experience.is_none(),
            "batch records experience per operation; put experience inside each operation instead"
        );
        let parsed = ParsedArgs::parse(&argv[1..])?;
        anyhow::ensure!(
            parsed.positionals.is_empty()
                && parsed.switches.is_empty()
                && parsed.options.keys().all(|key| key == "operations"),
            "batch accepts only options.operations: an array of config calls"
        );
        let source = parsed
            .one("operations")?
            .context("batch requires options.operations: an array of config calls")?;
        anyhow::ensure!(source.len() <= 128 * 1024, "batch is limited to 128 KiB");
        let operations: Vec<ConfigCommandParams> = serde_json::from_str(source).context("options.operations must be an array of config calls with argv, target_id, set, clear and options")?;
        anyhow::ensure!(
            !operations.is_empty() && operations.len() <= 64,
            "batch requires 1..64 operations"
        );
        let commands = operations
            .into_iter()
            .enumerate()
            .map(|(index, call)| {
                let experience = call.experience.clone();
                if let Some(experience) = &experience {
                    experience
                        .validate()
                        .with_context(|| format!("batch item {index}; no operations ran"))?;
                    anyhow::ensure!(
                        self.memory_enabled,
                        "batch item {index}: memory is disabled for this agent; enable memory in Tools before recording experience; no operations ran"
                    );
                }
                let argv = call
                    .into_argv()
                    .with_context(|| format!("batch item {index}; no operations ran"))?;
                Ok((argv, experience))
            })
            .collect::<Result<Vec<_>>>()?;
        match admit_batch_commands(commands.iter().map(|(argv, _)| argv.as_slice())) {
            (BatchAdmissionDecision::Admitted, None) => {}
            (BatchAdmissionDecision::RejectedNestedBatch, Some(index)) => {
                anyhow::bail!(
                    "batch item {index}: nested batches are not supported; no operations ran"
                );
            }
            (BatchAdmissionDecision::RejectedPluginRun, Some(index)) => {
                anyhow::bail!(
                    "batch item {index}: plugin run cannot be batched because each plugin execution owns its own tool-call receipt; invoke config plugin run directly (or via script); no operations ran"
                );
            }
            _ => unreachable!("rejected batch admission carries its failing index"),
        }
        for (index, (argv, experience)) in commands.iter().enumerate() {
            anyhow::ensure!(
                experience.is_none() || accepts_experience(argv),
                "batch item {index}: experience is recorded only by an edit, create, clone, disable, default or update write; remove it from this operation; no operations ran"
            );
        }
        let mut results = Vec::new();
        for (index, (argv, experience)) in commands.iter().enumerate() {
            let child = Self {
                execution: Arc::new(super::super::execution::ExecutionObservation::default()),
                experience: experience.clone(),
                batch_item: Some(index),
                ..self.clone()
            };
            let result = Box::pin(child.dispatch(argv)).await;
            log_config_call(
                argv,
                &json!({"argv":argv}).to_string(),
                config_help_resource(argv).is_some(),
                argv.iter().any(|word| word == "preview"),
                &result,
            );
            let receipt = child.execution.receipt();
            if receipt.mutation_entered {
                self.execution.enter_mutation();
            }
            match result {
                Ok(text) => results.push(json!({"index":index,"ok":true,"result":serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text)),"config_execution":receipt})),
                Err(error) => {
                    let deleting = argv.first().is_some_and(|word| word == "cleanup") || argv.iter().take(3).any(|word| word == "delete");
                    let (message, recovery) = child.failure_guidance(&error, argv, deleting);
                    results.push(json!({"index":index,"ok":false,"error":message,"recovery":recovery,"config_execution":receipt}));
                    return Err(BatchFailure { results, failed_index:index, unattempted:commands.len()-index-1 }.into());
                }
            }
        }
        ordered! {"completed":true,"atomic":false,"results":results}.pretty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum BatchAdmissionDecision {
    Admitted,
    RejectedNestedBatch,
    RejectedPluginRun,
}

pub(super) fn admit_batch_commands<'a, I>(commands: I) -> (BatchAdmissionDecision, Option<usize>)
where
    I: IntoIterator<Item = &'a [String]>,
{
    for (index, argv) in commands.into_iter().enumerate() {
        match classify_command(argv) {
            Some(CommandRoute::Batch) => {
                return (BatchAdmissionDecision::RejectedNestedBatch, Some(index));
            }
            Some(CommandRoute::PluginRun) => {
                return (BatchAdmissionDecision::RejectedPluginRun, Some(index));
            }
            Some(CommandRoute::Help(_) | CommandRoute::Command(_)) | None => {}
        }
    }
    (BatchAdmissionDecision::Admitted, None)
}

#[derive(Debug, thiserror::Error)]
#[error("batch stopped at item {failed_index}; earlier items keep their results; {unattempted} later items were not attempted")]
pub(super) struct BatchFailure {
    pub results: Vec<Value>,
    pub failed_index: usize,
    pub unattempted: usize,
}

impl BatchFailure {
    /// The stopped non-atomic batch an erased error carries as its root or as a context value.
    pub(super) fn in_error(error: &anyhow::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }
}

/// The agent whose anchor this exact-ID write is validated against, or `None`
/// when nothing selects the document.
///
/// A shared document is refused unless `acknowledged`, and the refusal names
/// every agent it would reach. When the caller is one of the referrers it is
/// the anchor, so the write is validated against the caller's own row rather
/// than whichever sibling happens to sort first; the authority check for the
/// other referrers is `ops::guard_shared_authority_in_txn`, inside the write
/// transaction.
async fn document_agent_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    target: SelfConfigTarget,
    owner: &str,
    id: &str,
    acknowledged: bool,
    invoking_agent: &str,
) -> Result<Option<String>> {
    let agents = ops::shared_referrers(txn, target, owner, id).await?;
    if agents.len() > 1 && !acknowledged {
        return Err(ops::shared_refusal(&agents));
    }
    if agents.iter().any(|agent| agent == invoking_agent) {
        return Ok(Some(invoking_agent.to_owned()));
    }
    Ok(agents.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn batch_admission_conforms_to_lean() {
        for help_variant in [
            argv(&["plugin", "run", "--help"]),
            argv(&["plugin", "run", "-h"]),
            argv(&["batch", "--help"]),
        ] {
            assert!(matches!(
                classify_command(&help_variant),
                Some(CommandRoute::Help(_))
            ));
        }
        gents_lean_vocab::families::plugin_receipt_batch_admission::replay::<
            BatchAdmissionDecision,
            String,
        >(|input| {
            let commands: Vec<Vec<String>> = input
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| match item.as_str() {
                    "ordinary" => argv(&["plugin", "list"]),
                    "help" => {
                        if index.is_multiple_of(2) {
                            argv(&["plugin", "run", "--help"])
                        } else {
                            argv(&["batch", "--help"])
                        }
                    }
                    "nested_batch" => argv(&["batch"]),
                    "plugin_run" => argv(&["plugin", "run", "team/demo"]),
                    other => panic!("unknown modeled batch item {other:?}"),
                })
                .collect();
            let (decision, failed_index) = admit_batch_commands(commands.iter().map(Vec::as_slice));
            gents_lean_vocab::families::plugin_receipt_batch_admission::BatchAdmissionOutput {
                decision,
                failed_index: failed_index.map(|idx| idx as u64),
            }
        });
    }
}
