use super::*;

pub(super) fn outcome_text(outcome: &PatchOutcome) -> Result<String> {
    gents_session::session::output_render::Ordered::reading_order(
        serde_json::to_value(outcome)?,
        &[
            "committed",
            "collection",
            "target_id",
            "agent_did",
            "connection",
            "created",
            "changed",
            "effect",
            "next_turn",
        ],
    )
    .pretty()
}

pub fn anchored_request(
    target: SelfConfigTarget,
    field: &'static str,
    patch: SelfConfigPatch,
) -> ApplyRequest<'static> {
    let mut request = ApplyRequest::new(target, patch);
    request.resolve_unique = Box::new(move |anchor| {
        if let Some(id) = anchor.ref_id(field) {
            return Ok(id);
        }
        if field == "tools_id" {
            let agent_did = anchor
                .doc
                .get("agent_did")
                .and_then(Value::as_str)
                .unwrap_or("<AGENT_DID>");
            let suggested_id = format!("{agent_did}:tools");
            return Err(command::CommandGuidance {
                message: format!(
                    "bound tools_id is missing on agent {agent_did:?}'s context; create a Tools document with {{\"argv\":[\"tools\",\"create\"],\"target_id\":{suggested_id:?}}} and attach it with {{\"argv\":[\"context\",\"update\"],\"options\":{{\"agent\":{agent_did:?}}},\"set\":{{\"tools_id\":{suggested_id:?}}}}}, then retry tools update"
                ),
                next_call: json!({"argv":["tools","create"],"target_id":suggested_id}),
            }
            .into());
        }
        Err(anyhow!("bound {field} is missing"))
    });
    request
}
#[cfg(any(test, feature = "test-fixtures"))]
pub fn agent_request(core: &SelfConfigCore, patch: SelfConfigPatch) -> ApplyRequest<'static> {
    let id = core.agent_did().to_owned();
    let mut request = ApplyRequest::new(SelfConfigTarget::Agent, patch);
    request.resolve_unique = Box::new(move |_| Ok(id.clone()));
    request.guard = Box::new(|_, stored, merged| guard_agent_keeps_reach(stored, merged));
    fence_profile_pick(&mut request);
    request
}
fn fence_profile_pick(request: &mut ApplyRequest<'static>) {
    request.validate = Box::new(|txn, anchor, stored, merged| {
        Box::pin(async move {
            let Some(next) = merged.get("inference_profile_id").and_then(Value::as_str) else {
                return Ok(());
            };
            let current = stored.get("inference_profile_id").and_then(Value::as_str);
            if current == Some(next) {
                return Ok(());
            }
            let owner = merged
                .get("node_did")
                .and_then(Value::as_str)
                .context("document is missing node_did")?;
            let current_backend = match current {
                Some(id) => Some(ops::profile_backend_id(txn, owner, id).await?),
                None => anchor
                    .profile
                    .get("backend_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            };
            let next_backend = ops::profile_backend_id(txn, owner, next).await?;
            gents_inference::operations::admit_backend_choice_in_txn(
                txn,
                owner,
                current_backend.as_deref(),
                &next_backend,
            )
            .await?;
            Ok(())
        })
    });
}

/// Model-facing patches may target any owned agent, including the invoking
/// configurator itself. Keep the shared-reference check inside the same
/// transaction as validation/publication so a stale preflight cannot
/// authorize a write.
///
/// `acknowledged` is passed in rather than read from `request.shared_ack`:
/// reading the field at call time made the answer depend on whether the caller
/// had already assigned it, which is how the bound `context update` path
/// silently ignored `options.shared = "acknowledge"`.
pub fn protect_working_agent(
    mut request: ApplyRequest<'static>,
    acknowledged: bool,
    holds_catalog_grant: bool,
) -> ApplyRequest<'static> {
    let target = request.target;
    let validate = request.validate;
    request.validate = Box::new(move |txn, anchor, stored, merged| {
        let validation = validate(txn, anchor, stored, merged);
        Box::pin(async move {
            let owner = anchor
                .doc
                .get("node_did")
                .and_then(Value::as_str)
                .context("selected agent is missing node_did")?;
            // A Context or Tools that more than one agent selects is refused
            // unless the caller acknowledged it; the refusal names every agent
            // the write would reach. The acknowledgement waives only that
            // refusal: it never widens who may write, so a shared edit still
            // needs the agent catalog grant.
            if target == SelfConfigTarget::AgentContext || target == SelfConfigTarget::Tools {
                let context_id = anchor.context.get("context_id").and_then(Value::as_str)
                    .context("selected agent has no context; create and select a Context before editing it or its Tools")?;
                ops::guard_shared_authority_in_txn(
                    txn,
                    SelfConfigTarget::AgentContext,
                    owner,
                    context_id,
                    acknowledged,
                    holds_catalog_grant,
                )
                .await?;
                if target == SelfConfigTarget::Tools {
                    let tools_id = stored
                        .get("tools_id")
                        .and_then(Value::as_str)
                        .context("selected Tools is missing tools_id")?;
                    ops::guard_shared_authority_in_txn(
                        txn,
                        SelfConfigTarget::Tools,
                        owner,
                        tools_id,
                        acknowledged,
                        holds_catalog_grant,
                    )
                    .await?;
                }
            }
            ops::guard_compaction_choice_in_txn(txn, target, anchor, stored, merged).await?;
            validation.await
        })
    });
    request
}

fn stored_host_root(stored: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    serde_json::from_value::<gents_documents::Tools>(gents_documents::strip_tenant_metadata(
        &serde_json::Value::Object(stored.clone()),
    ))
    .ok()?
    .host?
    .root
}

pub fn tools_request(core: &SelfConfigCore, patch: SelfConfigPatch) -> ApplyRequest<'static> {
    let mut request = anchored_request(SelfConfigTarget::Tools, "tools_id", patch);
    let ceiling_root = core.process_ceiling().root.clone();
    let node_did = core.node_did().to_owned();
    let held = core.held_grants().clone();
    request.normalize = Box::new(move |txn, _, stored, merged| {
        let ceiling_root = ceiling_root.clone();
        let node_did = node_did.clone();
        Box::pin(async move {
            let policy = crate::surface::load_workspace_root_policy_in_txn(
                txn,
                ceiling_root.as_deref(),
                &node_did,
            )
            .await?;
            let stored_root = stored_host_root(stored);
            let mut tools = decode_merged::<gents_documents::Tools>("Tools", merged)?;
            let missing_explicit_root = policy.configured
                && tools
                    .host
                    .as_ref()
                    .and_then(|host| host.root.as_deref())
                    .map(str::trim)
                    .is_none_or(str::is_empty);
            if let Err(error) =
                crate::surface::canonicalize_tools_root(&mut tools, &policy, stored_root.as_deref())
            {
                if missing_explicit_root
                    && crate::surface::ResolvedToolSelection::from_document(&tools)
                        .is_ok_and(|selection| selection.requires_filesystem_root())
                {
                    let root_hint = if let Some(root) =
                        stored_root.as_deref().filter(|r| !r.trim().is_empty())
                    {
                        format!(" Previous host.root was {root:?}; include \"root\": {root:?} inside set.host.")
                    } else if let [only] = policy.published.as_slice() {
                        let root = only.display().to_string();
                        format!(" Admitted workspace root on this node: {root:?}; set set.host.root to {root:?}.")
                    } else if !policy.published.is_empty() {
                        let roots: Vec<String> = policy
                            .published
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect();
                        format!(" Admitted workspace roots on this node: {roots:?}; set set.host.root to one of them.")
                    } else {
                        String::new()
                    };
                    return Err(command::CommandGuidance {
                        message: format!("{error:#}{root_hint}"),
                        next_call: json!({"argv": ["tools", "get"]}),
                    }
                    .into());
                }
                return Err(error);
            }
            let preserved_tenant_id = merged
                .get("tenant_id")
                .or_else(|| stored.get("tenant_id"))
                .cloned();
            let mut canonical = serde_json::to_value(tools)?
                .as_object()
                .context("canonical Tools document must be an object")?
                .clone();
            if let Some(tenant_id) = preserved_tenant_id {
                canonical.insert("tenant_id".to_owned(), tenant_id);
            }
            *merged = canonical;
            Ok(())
        })
    });
    request.validate = Box::new(move |_, _, stored, merged| {
        let stored = stored.clone();
        let merged = merged.clone();
        let held = held.clone();
        Box::pin(async move {
            validate_merged_selection(&merged)?;
            guard_tools_keep_grants(&held, Some(&stored), &merged)
        })
    });
    request.guard = Box::new(|_, stored, merged| guard_tools_keep_control(stored, merged));
    request
}
/// Refuses a Tools write that newly selects a plugin this node has not
/// installed or that silently drops a stored setting (Lean
/// `SelfConfig.ToolsSave.outcome`), for every agent the write targets. The
/// refusals are the ones `tools_operation::admit_tools_save` raises for any
/// client; here they are spelled as the config tool's calls. The sharing rule
/// is admitted by `protect_working_agent` from the anchored agent's referrers,
/// and the no-lockout rule by the patch engine, which runs this after it.
pub(super) fn refuse_unadmitted_tools_save<F>(
    mut request: ApplyRequest<'static>,
    held: OperatorGrants,
    holds_catalog: bool,
    is_node_admin: bool,
    allow_drop: BTreeSet<String>,
    qualify_tools_get: bool,
    installed: F,
) -> ApplyRequest<'static>
where
    F: Fn(&str) -> Result<()> + Send + Sync + 'static,
{
    use gents_protocol::operations::document::OperationActor;
    use gents_protocol::operations::tools::ToolsOperationError;
    let groups = request
        .patch
        .iter()
        .map(|(field, _)| field.clone())
        .collect::<Vec<_>>();
    request.admit = Box::new(move |stored, merged| {
        let is_tenant_doc = merged
            .get("tenant_id")
            .and_then(Value::as_str)
            .is_some_and(|tid| !tid.is_empty());
        let admitted = tools_operation::admit_tenant_tools_save(
            is_node_admin && !is_tenant_doc,
            &tools_operation::ToolsActor {
                actor: OperationActor::Agent,
                agent_held: held.clone(),
                holds_catalog,
                installed: Some(&installed),
            },
            tools_operation::ToolsCandidate {
                groups: &groups,
                allow_drop: &allow_drop,
                shared_acknowledged: true,
                stored: Some(stored),
                merged,
                agents: &[],
                own_control: Ok(()),
            },
        )?;
        match admitted {
            Ok(()) => Ok(()),
            Err(ToolsOperationError::DropsSettings { dropped, groups }) => {
                let qualified_tools_id = stored
                    .get("tools_id")
                    .and_then(Value::as_str)
                    .filter(|_| qualify_tools_get);
                let (read_cmd, next_call) = match qualified_tools_id {
                    Some(tools_id) => (
                        format!(r#"["tools","get",{tools_id:?}]"#),
                        json!({"argv": ["tools", "get", tools_id]}),
                    ),
                    None => (
                        r#"["tools","get"]"#.to_owned(),
                        json!({"argv": ["tools", "get"]}),
                    ),
                };
                let existing_groups: serde_json::Map<String, Value> = groups
                    .iter()
                    .filter_map(|group| {
                        stored
                            .get(group)
                            .filter(|value| !value.is_null())
                            .map(|value| (group.clone(), value.clone()))
                    })
                    .collect();
                let current_snapshot = (!existing_groups.is_empty())
                    .then(|| serde_json::to_string(&existing_groups).ok())
                    .flatten()
                    .map(|rendered| {
                        if rendered.len() <= 1_500 {
                            format!(" Current stored group(s) to merge into set: {rendered}.")
                        } else {
                            let keys: Vec<String> = existing_groups
                                .iter()
                                .map(|(group, value)| match value.as_object() {
                                    Some(obj) => {
                                        let fields: Vec<&str> =
                                            obj.keys().map(String::as_str).collect();
                                        format!("{group}: {fields:?}")
                                    }
                                    None => group.clone(),
                                })
                                .collect();
                            format!(
                                " Existing keys in stored group(s) to preserve: {}.",
                                keys.join("; ")
                            )
                        }
                    })
                    .unwrap_or_default();
                Err(command::CommandGuidance {
                    message: format!(
                        "set replaces the whole top-level group, so this would drop existing settings from these Tools: {}.{} Merge every existing field you want to keep back into set (or read full Tools with {read_cmd}) and retry — or to drop those fields intentionally pass options={{\"allow_drop\":{:?}}}",
                        dropped.join(", "),
                        current_snapshot,
                        groups.join(",")
                    ),
                    next_call,
                }
                .into())
            }
            Err(ToolsOperationError::PluginNotInstalled { plugin, reason }) => {
                Err(command::CommandGuidance {
                    message: format!(
                        "nothing was changed: these Tools would select plugin {plugin}, which is not installed on this node ({reason}). An agent whose Tools select a plugin that is not installed cannot load its tools and fails its next request. Install the pack that ships {plugin}, then select it with pack wire, which pins the installed digest and writes its job block"
                    ),
                    next_call: json!({"argv":["pack","preview","install","<PACK>"]}),
                }
                .into())
            }
            Err(error @ ToolsOperationError::ExceedsTenantCeiling { .. }) => {
                let next_call = match stored
                    .get("tools_id")
                    .and_then(Value::as_str)
                    .filter(|_| qualify_tools_get)
                {
                    Some(tools_id) => json!({"argv": ["tools", "get"], "target_id": tools_id}),
                    None => command::guidance::next_call(error.recovery()),
                };
                Err(command::CommandGuidance {
                    message: error.to_string(),
                    next_call,
                }
                .into())
            }
            Err(other) => Err(other.into()),
        }
    });
    request
}

pub fn profile_request(patch: SelfConfigPatch) -> ApplyRequest<'static> {
    anchored_request(
        SelfConfigTarget::InferenceProfile,
        "inference_profile_id",
        patch,
    )
}
pub fn profile_create_request(
    owner: String,
    profile_id: String,
    patch: SelfConfigPatch,
) -> ApplyRequest<'static> {
    let mut request = ApplyRequest::new(SelfConfigTarget::InferenceProfile, patch);
    request.allow_create = true;
    request.require_create = true;
    request.guard_selected_chain = false;
    request.resolve_unique = Box::new(move |_| Ok(profile_id.clone()));
    request.on_create = Box::new(move |id, merged| {
        merged.insert("profile_id".into(), json!(id));
        merged.insert("node_did".into(), json!(owner));
        Ok(())
    });
    request
}
pub fn profile_target_request(
    target: Option<&str>,
    patch: SelfConfigPatch,
) -> Result<ApplyRequest<'static>> {
    Ok(match target.unwrap_or("profile") {
        "profile" => profile_request(patch),
        "sampling" => anchored_request(SelfConfigTarget::InferenceSampling, "sampling_id", patch),
        "execution" => {
            anchored_request(SelfConfigTarget::InferenceExecution, "execution_id", patch)
        }
        "retry_policy" => anchored_request(
            SelfConfigTarget::InferenceRetryPolicy,
            "retry_policy_id",
            patch,
        ),
        "compaction" => {
            let mut request =
                anchored_request(SelfConfigTarget::Compaction, "compaction_id", patch);
            fence_profile_pick(&mut request);
            request
        }
        other => bail!("unknown profile target {other:?}"),
    })
}
pub fn backend_request(patch: SelfConfigPatch) -> ApplyRequest<'static> {
    let mut request = anchored_request(SelfConfigTarget::InferenceBackend, "backend_id", patch);
    request.guard = Box::new(|_, _, merged| {
        anyhow::ensure!(
            merged.get("enabled").and_then(Value::as_bool) != Some(false),
            "no-lockout guard: backend must remain enabled"
        );
        Ok(())
    });
    request
}
pub(super) fn local_backend_create_request(
    owner: String,
    backend_id: String,
    endpoint: String,
    name: Option<String>,
    wire_api: Option<gents_loop::openai_wire::OpenAiWireApi>,
) -> ApplyRequest<'static> {
    let mut patch = vec![
        (
            "name".into(),
            Some(json!(name.unwrap_or_else(|| format!("Local {backend_id}")))),
        ),
        (
            "provider_kind".into(),
            Some(json!(
                gents_inference::backends::provider::BackendProviderKind::OpenAiCompatible
            )),
        ),
        ("endpoint".into(), Some(json!(endpoint))),
        ("auth".into(), Some(json!({"kind": "unauthenticated"}))),
    ];
    if let Some(wire_api) = wire_api {
        patch.push(("openai_wire_api".into(), Some(json!(wire_api))));
    }
    let mut request = ApplyRequest::new(SelfConfigTarget::InferenceBackend, patch);
    request.allow_create = true;
    request.require_create = true;
    request.guard_selected_chain = false;
    request.resolve_unique = Box::new(move |_| Ok(backend_id.clone()));
    request.on_create = Box::new(move |id, merged| {
        merged.insert("backend_id".into(), json!(id));
        merged.insert("node_did".into(), json!(owner));
        Ok(())
    });
    request
}
pub(super) fn automation_request(
    core: &SelfConfigCore,
    target: SelfConfigTarget,
    id: String,
    patch: SelfConfigPatch,
) -> ApplyRequest<'static> {
    let owner = core.node_did().to_owned();
    let agent = core.agent_did().to_owned();
    let mut request = ApplyRequest::new(target, patch);
    request.allow_create = true;
    request.resolve_unique = Box::new(move |_| Ok(id.clone()));
    request.on_create = Box::new(move |id, merged| {
        merged.insert(target.unique_field().into(), json!(id));
        merged.insert("node_did".into(), json!(owner));
        if target == SelfConfigTarget::Task {
            merged.insert("agent_did".into(), json!(agent));
        }
        Ok(())
    });
    let core = core.clone();
    request.validate = Box::new(move |txn, anchor, stored, merged| {
        let core = core.clone();
        let stored = stored.clone();
        let merged = merged.clone();
        Box::pin(async move {
            if target == SelfConfigTarget::Task {
                anyhow::ensure!(
                    merged.get("agent_did").and_then(Value::as_str) == Some(core.agent_did()),
                    "task belongs to agent {:?}, not {:?}; retry with options.agent set to its owner; to run a different agent, create a separate task",
                    merged.get("agent_did").and_then(Value::as_str),
                    core.agent_did()
                );
                if merged.get("command").is_some_and(|value| !value.is_null()) {
                    anyhow::bail!("Task.command cannot be authored or modified via self-config");
                }
                let has_hooks = merged
                    .get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|hooks| !hooks.is_empty());
                if has_hooks {
                    anyhow::ensure!(
                        core.host_bash_write(),
                        "Task.hooks require host.bash write access (BashMode::Unrestricted with unrestricted execution mode)"
                    );
                    let tools_id = anchor.ref_id("tools_id").ok_or_else(|| {
                        anyhow!(
                            "Task.hooks require the task's target Agent ({}) to hold host.bash write access",
                            core.agent_did()
                        )
                    })?;
                    let (_, tools_doc) = ops::read_owned_doc(
                        txn,
                        SelfConfigTarget::Tools,
                        core.node_did(),
                        &tools_id,
                    )
                    .await?
                    .ok_or_else(|| {
                        anyhow!(
                            "Task.hooks require the task's target Agent ({}) to hold host.bash write access",
                            core.agent_did()
                        )
                    })?;
                    let tools: gents_documents::Tools = serde_json::from_value(
                        gents_documents::strip_tenant_metadata(&Value::Object(tools_doc)),
                    )?;
                    let target_allows_bash_write =
                        crate::surface::ResolvedToolSelection::from_document(&tools)
                            .is_ok_and(|selection| selection.permits_host_bash_write());
                    anyhow::ensure!(
                        target_allows_bash_write,
                        "Task.hooks require the task's target Agent ({}) to hold host.bash write access",
                        core.agent_did()
                    );
                }
            }
            // Packs may publish an event source before installing its schema;
            // a collection missing here is a typo that would never fire.
            if target == SelfConfigTarget::EventSource {
                if let Some(collection) = merged.get("source_collection").and_then(Value::as_str) {
                    gents_documents::reject_protected_collection_name(collection)?;
                    anyhow::ensure!(
                        gents_documents::collection_is_installed(txn, collection).await?,
                        "event source source_collection {collection:?} is not an installed collection; install its schema first with db (argv:[\"help\",\"schema\",\"collection\"])"
                    );
                }
                if let Some(filter) = merged.get("filter").filter(|value| !value.is_null()) {
                    anyhow::ensure!(
                        filter.is_string(),
                        "filter must be a string holding a GraphQL object literal with unquoted keys, e.g. \"{{status: {{_eq: \\\"open\\\"}}}}\", not a JSON object; see [\"help\",\"event-source\"]"
                    );
                }
            }
            if target == SelfConfigTarget::Trigger {
                for doc in [&stored, &merged].into_iter().filter(|doc| !doc.is_empty()) {
                    let task = doc
                        .get("task_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow!("Trigger.task_id must name an existing Task; inspect tasks with {{\"argv\":[\"task\",\"list\"]}}"))?;
                    anyhow::ensure!(
                        core.task_owned(txn, anchor, task).await?,
                        "Trigger.task_id {task:?} must reference a Task owned by selected agent {:?}. Inspect it with {{\"argv\":[\"task\",\"get\"],\"target_id\":{task:?}}}. Create a missing Task first with options.agent set to that owner. An existing Trigger cannot switch task owners; create a separate Trigger for a different owner and preserve the current workflow until its replacement is valid",
                        core.agent_did()
                    );
                    if !core.host_bash_write() {
                        if let Some((_, task_doc)) =
                            ops::read_owned_doc(txn, SelfConfigTarget::Task, core.node_did(), task)
                                .await?
                        {
                            if task_doc
                                .get("command")
                                .is_some_and(|value| !value.is_null())
                            {
                                anyhow::bail!(
                                    "Trigger.task_id {task:?} references a command Task, which requires host.bash write access"
                                );
                            }
                        }
                    }
                }
            }
            Ok(())
        })
    });
    request
}
pub(super) fn automation_target(kind: &str) -> Result<SelfConfigTarget> {
    match kind {
        "task" => Ok(SelfConfigTarget::Task),
        "schedule" => Ok(SelfConfigTarget::Schedule),
        "trigger" => Ok(SelfConfigTarget::Trigger),
        "event_source" => Ok(SelfConfigTarget::EventSource),
        _ => {
            bail!("unknown automation kind {kind:?}; use task, schedule, trigger, or event_source")
        }
    }
}
