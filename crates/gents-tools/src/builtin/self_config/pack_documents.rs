use super::*;
use gents_session::session::output_render::ordered;

impl PackInstaller {
    pub async fn documents(
        &self,
        operation: PackOperation,
        args: &PackChangeInput,
        distribution: &Distribution,
        commit: bool,
        edited: EditedDocuments,
        move_pin_tools: &[String],
    ) -> anyhow::Result<String> {
        let verb = operation.as_str();
        let access = self.core.access()?;
        let packs = self.packs(&access);
        let node_binding = self.core.refresh_node_binding().await?;
        let plan = packs
            .plan_documents(verb, args, distribution, node_binding.as_ref())
            .await?;
        let (prior, dependencies) = (plan.prior, plan.dependencies);
        let preview_installed = prior
            .as_ref()
            .map(serde_json::to_value)
            .transpose()?
            .unwrap_or(Value::Bool(false));
        if !commit && !plan.missing_slots.is_empty() {
            // Incomplete previews still must reject unauthorized supplied bindings.
            // Complete previews and installs retain the prepared-binding fence below.
            for preview in &plan.inspected {
                self.fence_bindings(&preview.bindings).await?;
            }
            return ordered! {
                "ready": false, "committed": false,
                "missing_inference_slots": plan.missing_slots,
                "next": "repeat --inference-slot NAME=PROFILE_ID for every missing slot, using exact eligible profile IDs",
                "inference": without_nulls(serde_json::to_value(&plan.inspected)?),
                "operation": verb,
                "package": distribution.manifest().name, "version": distribution.manifest().version,
                "installed": preview_installed,
                "source": distribution.source(), "artifact_digest": distribution.digest(),
            }
            .pretty();
        }
        let provisioner = match (self.core.runtime_identity().ok(), self.actor.as_deref()) {
            (Some(runtime), Some(actor)) => Some(node_packs::AgentProvisioner {
                node: &self.node,
                runtime,
                actor: Some(actor),
                selected_agent_did: Some(self.core.agent_did()),
                node_binding: node_binding.as_ref(),
            }),
            _ => None,
        };
        let mut prepared = packs
            .prepare_documents(
                args,
                distribution,
                &dependencies,
                commit,
                provisioner.as_ref(),
            )
            .await?;
        if commit && !move_pin_tools.is_empty() {
            prepared
                .prepare_pin_migration_for_home(
                    &access,
                    self.core.node_did(),
                    distribution.archive(),
                    self.home(),
                    move_pin_tools,
                )
                .await?;
        }
        let drift = gents_pack::operations::pack::drift_policy(edited);
        let root_coordinate = distribution.coordinate();
        let mut planned_declared_collections = DeclaredCollectionsByPack::new();
        for dep in prepared
            .dependencies
            .iter()
            .filter(|dep| dep.writes_documents())
        {
            planned_declared_collections.insert(
                dep.coordinate().to_owned(),
                dep.declared_collections.clone(),
            );
        }
        planned_declared_collections.insert(
            root_coordinate.clone(),
            prepared.declared_collections.clone(),
        );
        let grants_guard = std::sync::Arc::new(PackGrantsGuard::new(
            self.core.held_grants().clone(),
            self.core.host_bash_write(),
            self.core.node_did().to_owned(),
            drift,
            prepared
                .dependencies
                .iter()
                .filter(|dep| dep.writes_documents())
                .map(|dep| PackGrantScope {
                    coordinate: dep.coordinate(),
                    config: &dep.config,
                })
                .chain(std::iter::once(PackGrantScope {
                    coordinate: root_coordinate.as_str(),
                    config: &prepared.config,
                })),
        )?);
        let planned_for_check = std::sync::Arc::new(planned_declared_collections);
        let authorized_write_collections = access
            .transact_readonly("self_config.pack_tools_grants", |txn| {
                let guard = grants_guard.clone();
                let planned = planned_for_check.clone();
                Box::pin(async move { guard.check_in_txn_with_report(txn, &planned).await })
            })
            .await?;
        let blockers = packs.install_blockers_for_prepared(
            distribution.manifest(),
            distribution.digest(),
            &prepared,
        );
        // Inference slot bindings pick provider accounts exactly like the
        // install lifecycle: every selected profile must be account-free or on
        // its provider's default account. Fence before the preview return or
        // any installation side effect so a documents pack cannot publish
        // records or plugins through a binding an install would refuse.
        self.fence_bindings(&prepared.inference.bindings).await?;
        for dependency in &prepared.dependencies {
            self.fence_bindings(&dependency.inference.bindings).await?;
        }
        let schemas = packs.schema_previews(distribution).await?;
        let base_authority =
            packs.authority_asked_for_prepared(distribution.manifest(), &prepared)?;
        // A shipped job block is granted by this install under pack authority
        // (Lean `packJobBlockAdmissible`); the receipt records the grant and
        // what `check` leaves refused.
        let job_blocks = gents_documents::plugin_job_settings::dynamic_check_notices(
            prepared
                .config
                .tools
                .iter()
                .chain(prepared.dependencies.iter().flat_map(|d| &d.config.tools)),
        );
        let dependency_receipts = dependencies.iter().map(|dependency| json!({
            "coordinate": dependency.coordinate(),
            "version": dependency.manifest().version, "artifact_digest": dependency.digest(),
        })).collect::<Vec<_>>();
        if !commit {
            let classified = self.classify_pin_conflicts(distribution).await?;
            let edited_documents = self
                .edited_documents(&distribution.coordinate(), false)
                .await?;
            let edited_undecided = edited_documents.is_some() && edited == EditedDocuments::Refuse;
            let ready = blockers.is_empty() && classified.blocking.is_empty() && !edited_undecided;
            let mut preview_authority = base_authority;
            preview_authority.extend(authorized_write_collections);
            let apply_with = ready.then(|| {
                pack_installer::pack_apply_call(
                    operation,
                    distribution,
                    args,
                    edited,
                    &classified.movable_tools,
                )
            });
            let next_call = classified.blocking.first().map(|conflict| {
                json!({
                    "argv": ["tools", "get"],
                    "options": {"agent": conflict.agent},
                })
            });
            return ordered! {
                "ready": ready, "committed": false,
                "installed": preview_installed,
                "note": ready.then_some("Preview only — no changes are applied until you run apply_with."),
                "apply_with": apply_with,
                "next_call": next_call,
                "installation_blockers": blockers,
                "pin_conflicts": (!classified.rows.is_empty()).then_some(&classified.rows),
                "edited_documents": edited_documents,
                "would_grant": preview_authority,
                "job_blocks": (!job_blocks.is_empty()).then_some(&job_blocks),
                "operation": verb,
                "package": distribution.manifest().name, "version": distribution.manifest().version,
                "inference": bound_inference(serde_json::to_value(&prepared.inference)?),
                "dependency_inference": (!prepared.dependency_inference.is_empty()).then_some(&prepared.dependency_inference),
                "dependencies": (!dependency_receipts.is_empty()).then_some(&dependency_receipts),
                "schemas": schemas.iter().map(schema_summary).collect::<anyhow::Result<Vec<_>>>()?,
                "materialized_ids": prepared.materialized_ids()?,
                "source": distribution.source(), "artifact_digest": distribution.digest(),
                "registry_artifact_digest": distribution.registry_artifact_digest(),
            }
            .pretty();
        }
        anyhow::ensure!(
            blockers.is_empty(),
            "pack plugins require operator authorization: {blockers:?}"
        );
        let (receipt, mut effective) = packs
            .install_documents_with_guard(
                distribution,
                &dependencies,
                &prepared,
                drift,
                &gents_inference::resolved::ProviderProfilePolicy,
                Some(grants_guard.clone()),
            )
            .await?;
        let mut granted_authority = base_authority;
        granted_authority.extend(grants_guard.take_committed_disclosed());
        // Reader on a published root is the User's to grant, so an agent the
        // pack ships with host tools waits for it; the receipt names the step.
        // The pack and each dependency it installed: a dependency's agents
        // run under the same root as the pack's own.
        let coordinates: Vec<String> = std::iter::once(distribution.coordinate())
            .chain(
                dependencies
                    .iter()
                    .map(|dependency| dependency.coordinate()),
            )
            .collect();
        let host_root_access = crate::surface::pack_root_readers(
            &access,
            self.core.node_did(),
            &coordinates,
            PackActor::Agent,
        )
        .await?
        .into_iter()
        .map(|reader| {
            let published = (reader.action
                == gents_protocol::operations::pack::ReaderAction::ReportGrantStep)
                .then_some(reader.root.as_str());
            crate::surface::reader_grant_step(&reader.agent, published, None, prior.is_none())
        })
        .collect::<Vec<_>>();
        if let Some(record) = effective.as_object_mut() {
            record.remove("source");
        }
        ordered! {
            "effect": "The document pack is installed.",
            "host_root_access": (!host_root_access.is_empty()).then_some(&host_root_access),
            "effective": effective,
            "install": without_empty_lists(serde_json::to_value(&receipt)?),
            "granted_authority": granted_authority,
            "job_blocks": (!job_blocks.is_empty()).then_some(&job_blocks),
            "operation": verb,
            "inference": bound_inference(serde_json::to_value(&prepared.inference)?),
            "dependency_inference": (!prepared.dependency_inference.is_empty()).then_some(&prepared.dependency_inference),
            "dependencies": (!dependency_receipts.is_empty()).then_some(&dependency_receipts),
            "source": distribution.source(), "artifact_digest": distribution.digest(),
            "registry_artifact_digest": distribution.registry_artifact_digest(),
        }
        .pretty()
    }
}

/// Every slot is bound, so the receipt keeps the bindings and slots and leaves
/// the eligible-profile inventory to `profile list`.
fn bound_inference(mut inference: Value) -> Value {
    if let Some(object) = inference.as_object_mut() {
        object.remove("profiles");
    }
    without_nulls(inference)
}

fn without_nulls(mut value: Value) -> Value {
    match &mut value {
        Value::Object(object) => {
            object.retain(|_, field| !field.is_null());
            for field in object.values_mut() {
                *field = without_nulls(field.take());
            }
        }
        Value::Array(items) => {
            for item in items {
                *item = without_nulls(item.take());
            }
        }
        _ => {}
    }
    value
}

/// An install receipt's empty `adopted`, `kept`, `removed` and `replaced`
/// lists say nothing; a present list is always non-empty.
fn without_empty_lists(mut receipt: Value) -> Value {
    if let Some(object) = receipt.as_object_mut() {
        object.retain(|_, field| field.as_array().is_none_or(|items| !items.is_empty()));
    }
    receipt
}

/// What a schema preview decides for an install: which collections it brings
/// and whether they need publishing. Contract digests stay with the schema tool.
fn schema_summary(schema: &impl serde::Serialize) -> anyhow::Result<Value> {
    let schema = serde_json::to_value(schema)?;
    let mut summary = json!({
        "collections": schema["collection_contracts"].as_object().map(|contracts| contracts.keys().collect::<Vec<_>>()),
        "requires_publication": schema["requires_publication"],
    });
    if schema["field_deltas"]
        .as_object()
        .is_some_and(|deltas| !deltas.is_empty())
    {
        summary["field_deltas"] = schema["field_deltas"].clone();
    }
    Ok(summary)
}

pub(super) struct PackGrantScope<'a> {
    pub coordinate: &'a str,
    pub config: &'a gents_documents::PackConfig,
}

pub(super) type DeclaredCollectionsByPack = std::collections::BTreeMap<
    String,
    Vec<gents_pack::pack::collection_ownership::PackDeclaredCollectionStatus>,
>;

struct ShippedContext {
    coordinate: String,
    context_id: String,
    document: serde_json::Map<String, Value>,
    tools_id: Option<String>,
}

struct ShippedAgent {
    coordinate: String,
    agent_did: String,
    document: serde_json::Map<String, Value>,
    context_id: Option<String>,
}

/// Enforces `SelfConfig.keepsGrants` and `SelfConfig.reselectionKeepsGrants`
/// over the effective pack graph (shipped `Tools`, `AgentContext`, and `Agent`
/// rows across writing dependencies + root in stage order) inside the
/// publication transaction. Under [`gents_pack::pack::DriftPolicy::Keep`] an
/// existing live row may outlive the shipped one, so a selection is judged by
/// the live row.
pub(super) struct PackGrantsGuard {
    held_grants: ops::OperatorGrants,
    host_bash_write: bool,
    node_did: String,
    drift: gents_pack::pack::DriftPolicy,
    shipped_tools: Vec<(String, String, serde_json::Map<String, Value>)>,
    final_shipped_tools: rapidhash::RapidHashMap<String, (String, serde_json::Map<String, Value>)>,
    shipped_contexts: Vec<ShippedContext>,
    final_shipped_contexts: rapidhash::RapidHashMap<String, ShippedContext>,
    shipped_agents: Vec<ShippedAgent>,
    shipped_tasks: Vec<gents_documents::Task>,
    committed_disclosed: std::sync::Mutex<Vec<Value>>,
}

impl PackGrantsGuard {
    pub(super) fn new<'a>(
        held_grants: ops::OperatorGrants,
        host_bash_write: bool,
        node_did: String,
        drift: gents_pack::pack::DriftPolicy,
        scopes: impl Iterator<Item = PackGrantScope<'a>>,
    ) -> anyhow::Result<Self> {
        let mut shipped_tools = Vec::new();
        let mut final_shipped_tools: rapidhash::RapidHashMap<
            String,
            (String, serde_json::Map<String, Value>),
        > = rapidhash::RapidHashMap::default();
        let mut shipped_contexts = Vec::new();
        let mut final_shipped_contexts: rapidhash::RapidHashMap<String, ShippedContext> =
            rapidhash::RapidHashMap::default();
        let mut shipped_agents = Vec::new();
        let mut shipped_tasks = Vec::new();
        for scope in scopes {
            for tools in &scope.config.tools {
                if let Some((existing_coord, _)) = final_shipped_tools.get(&tools.tools_id) {
                    anyhow::ensure!(
                        existing_coord == scope.coordinate,
                        "pack {} and pack {} both ship Tools {:?}; duplicate Tools IDs across packs in one install graph are refused",
                        existing_coord,
                        scope.coordinate,
                        tools.tools_id,
                    );
                }
                let candidate = serde_json::to_value(tools)?
                    .as_object()
                    .cloned()
                    .context("pack Tools document must serialize as a JSON object")?;
                final_shipped_tools.insert(
                    tools.tools_id.clone(),
                    (scope.coordinate.to_owned(), candidate.clone()),
                );
                shipped_tools.push((
                    scope.coordinate.to_owned(),
                    tools.tools_id.clone(),
                    candidate,
                ));
            }
            for context in &scope.config.contexts {
                if let Some(existing) = final_shipped_contexts.get(&context.context_id) {
                    anyhow::ensure!(
                        existing.coordinate == scope.coordinate,
                        "pack {} and pack {} both ship AgentContext {:?}; duplicate AgentContext IDs across packs in one install graph are refused",
                        existing.coordinate,
                        scope.coordinate,
                        context.context_id,
                    );
                }
                let candidate = serde_json::to_value(context)?
                    .as_object()
                    .cloned()
                    .context("pack AgentContext document must serialize as a JSON object")?;
                let tools_id = context
                    .tools_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .map(ToOwned::to_owned);
                final_shipped_contexts.insert(
                    context.context_id.clone(),
                    ShippedContext {
                        coordinate: scope.coordinate.to_owned(),
                        context_id: context.context_id.clone(),
                        document: candidate.clone(),
                        tools_id: tools_id.clone(),
                    },
                );
                shipped_contexts.push(ShippedContext {
                    coordinate: scope.coordinate.to_owned(),
                    context_id: context.context_id.clone(),
                    document: candidate,
                    tools_id,
                });
            }
            for agent in &scope.config.agents {
                let candidate = serde_json::to_value(agent)?
                    .as_object()
                    .cloned()
                    .context("pack Agent document must serialize as a JSON object")?;
                let context_id = agent
                    .context_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .map(ToOwned::to_owned);
                shipped_agents.push(ShippedAgent {
                    coordinate: scope.coordinate.to_owned(),
                    agent_did: agent.agent_did.clone(),
                    document: candidate,
                    context_id,
                });
            }
            shipped_tasks.extend(scope.config.tasks.iter().cloned());
        }
        Ok(Self {
            held_grants,
            host_bash_write,
            node_did,
            drift,
            shipped_tools,
            final_shipped_tools,
            shipped_contexts,
            final_shipped_contexts,
            shipped_agents,
            shipped_tasks,
            committed_disclosed: std::sync::Mutex::new(Vec::new()),
        })
    }

    pub(super) fn take_committed_disclosed(&self) -> Vec<Value> {
        self.committed_disclosed
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    fn effective_held_grants(
        &self,
        coordinate: &str,
        declared_collections: &DeclaredCollectionsByPack,
        live_records: &std::collections::BTreeMap<
            String,
            Vec<gents_pack::pack::collection_ownership::RecordedCollection>,
        >,
        live_owners_by_collection: &std::collections::BTreeMap<String, Vec<String>>,
    ) -> ops::OperatorGrants {
        let declared = declared_collections
            .get(coordinate)
            .map(Vec::as_slice)
            .unwrap_or_default();
        self.held_grants
            .for_pack_install(declared.iter().filter_map(|col| {
                let recorded_introduced_by_this_pack =
                    live_records.get(coordinate).is_some_and(|entries| {
                        entries
                            .iter()
                            .any(|entry| entry.name == col.name && entry.introduced_by_pack)
                    });
                let recorded_declared_by_other_pack = live_owners_by_collection
                    .get(&col.name)
                    .is_some_and(|owners| owners.iter().any(|other| other != coordinate));
                let fact = gents_session::agent_operations::derive_pack_collection_fact(
                    gents_session::agent_operations::PackCollectionInputs {
                        declared_by_this_pack: true,
                        published_by_this_pack_in_this_install: col.published_by_this_pack,
                        already_live_before_install: col.already_live_before_install,
                        recorded_introduced_by_this_pack,
                        recorded_declared_by_other_pack,
                        published_by_other_pack_in_same_graph: col
                            .published_by_other_pack_in_same_graph,
                        protected_or_managed: gents_documents::is_protected_or_managed_collection(
                            &col.name,
                        ),
                    },
                )?;
                Some((col.name.as_str(), fact))
            }))
    }

    async fn read_doc_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        collection: gents_store::collection::Collection,
        id: &str,
    ) -> anyhow::Result<Option<serde_json::Map<String, Value>>> {
        Ok(
            gents_documents::read_desired_state_record_in_txn(txn, collection, &self.node_did, id)
                .await?
                .and_then(|(_, value)| value.as_object().cloned()),
        )
    }

    async fn effective_tools_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        tools_id: Option<&str>,
    ) -> anyhow::Result<Option<serde_json::Map<String, Value>>> {
        let Some(id) = tools_id.filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let Some((coordinate, shipped)) = self.final_shipped_tools.get(id) else {
            return self
                .read_doc_in_txn(txn, gents_store::collection::Collection::Tools, id)
                .await;
        };
        if self.drift == gents_pack::pack::DriftPolicy::Keep {
            if let Some(live) = self
                .read_doc_in_txn(txn, gents_store::collection::Collection::Tools, id)
                .await?
            {
                if gents_pack::pack::will_keep_live_document_in_txn(
                    txn,
                    &self.node_did,
                    coordinate,
                    gents_store::collection::Collection::Tools,
                    id,
                    &live,
                    shipped,
                )
                .await?
                {
                    return Ok(Some(live));
                }
            }
        }
        Ok(Some(shipped.clone()))
    }

    async fn stored_context_tools_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        context_id: Option<&str>,
    ) -> anyhow::Result<Option<serde_json::Map<String, Value>>> {
        let Some(id) = context_id.filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let Some(context) = self
            .read_doc_in_txn(txn, gents_store::collection::Collection::AgentContext, id)
            .await?
        else {
            return Ok(None);
        };
        let tools_id = context
            .get("tools_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        match tools_id {
            Some(tid) => {
                self.read_doc_in_txn(txn, gents_store::collection::Collection::Tools, tid)
                    .await
            }
            None => Ok(None),
        }
    }

    async fn effective_context_tools_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        context_id: Option<&str>,
    ) -> anyhow::Result<Option<serde_json::Map<String, Value>>> {
        let Some(id) = context_id.filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let tools_id = match self.final_shipped_contexts.get(id) {
            None => self
                .read_doc_in_txn(txn, gents_store::collection::Collection::AgentContext, id)
                .await?
                .and_then(|context| {
                    context
                        .get("tools_id")
                        .and_then(Value::as_str)
                        .filter(|tid| !tid.is_empty())
                        .map(ToOwned::to_owned)
                }),
            Some(shipped) => {
                let mut kept_tools_id = None;
                if self.drift == gents_pack::pack::DriftPolicy::Keep {
                    if let Some(live) = self
                        .read_doc_in_txn(txn, gents_store::collection::Collection::AgentContext, id)
                        .await?
                    {
                        if gents_pack::pack::will_keep_live_document_in_txn(
                            txn,
                            &self.node_did,
                            &shipped.coordinate,
                            gents_store::collection::Collection::AgentContext,
                            id,
                            &live,
                            &shipped.document,
                        )
                        .await?
                        {
                            kept_tools_id = Some(
                                live.get("tools_id")
                                    .and_then(Value::as_str)
                                    .filter(|tid| !tid.is_empty())
                                    .map(ToOwned::to_owned),
                            );
                        }
                    }
                }
                kept_tools_id.unwrap_or_else(|| shipped.tools_id.clone())
            }
        };
        self.effective_tools_in_txn(txn, tools_id.as_deref()).await
    }

    fn record_pack_authorized_writes(
        &self,
        disclosed: &mut std::collections::BTreeMap<
            (String, String),
            std::collections::BTreeSet<String>,
        >,
        coordinate: &str,
        tools_id: &str,
        effective_held: &ops::OperatorGrants,
        before: Option<&serde_json::Map<String, Value>>,
        after: &serde_json::Map<String, Value>,
    ) -> anyhow::Result<()> {
        if self.held_grants.all_write_collections || !self.held_grants.pack_authority {
            return Ok(());
        }
        let before_grants = before
            .map(ops::OperatorGrants::from_tools_json)
            .transpose()?
            .unwrap_or_default();
        let after_grants = ops::OperatorGrants::from_tools_json(after)?;
        for col in &after_grants.write_collections {
            if !before_grants.write_collections.contains(col)
                && !self.held_grants.write_collections.contains(col)
                && effective_held.write_collections.contains(col)
            {
                disclosed
                    .entry((coordinate.to_owned(), tools_id.to_owned()))
                    .or_default()
                    .insert(col.clone());
            }
        }
        Ok(())
    }

    pub(super) async fn check_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        declared_collections: &DeclaredCollectionsByPack,
    ) -> anyhow::Result<()> {
        let report = self
            .check_in_txn_with_report(txn, declared_collections)
            .await?;
        if let Ok(mut guard) = self.committed_disclosed.lock() {
            *guard = report;
        }
        Ok(())
    }

    pub(super) async fn check_in_txn_with_report(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        declared_collections: &DeclaredCollectionsByPack,
    ) -> anyhow::Result<Vec<Value>> {
        let mut disclosed: std::collections::BTreeMap<
            (String, String),
            std::collections::BTreeSet<String>,
        > = std::collections::BTreeMap::new();
        let live_records =
            gents_pack::pack::collection_ownership::list_pack_collection_records_in_txn(
                txn,
                &self.node_did,
            )
            .await?;
        let mut live_owners_by_collection: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for (coordinate, entries) in &live_records {
            for entry in entries {
                live_owners_by_collection
                    .entry(entry.name.clone())
                    .or_default()
                    .push(coordinate.clone());
            }
        }
        for (coordinate, tools_id, candidate) in &self.shipped_tools {
            let stored = self
                .read_doc_in_txn(txn, gents_store::collection::Collection::Tools, tools_id)
                .await?;
            let kept_live = match (&stored, self.drift) {
                (Some(live), gents_pack::pack::DriftPolicy::Keep) => {
                    gents_pack::pack::will_keep_live_document_in_txn(
                        txn,
                        &self.node_did,
                        coordinate,
                        gents_store::collection::Collection::Tools,
                        tools_id,
                        live,
                        candidate,
                    )
                    .await?
                }
                _ => false,
            };
            if kept_live {
                continue;
            }
            let effective_held = self.effective_held_grants(
                coordinate,
                declared_collections,
                &live_records,
                &live_owners_by_collection,
            );
            ops::guard_tools_keep_grants(&effective_held, stored.as_ref(), candidate)?;
            self.record_pack_authorized_writes(
                &mut disclosed,
                coordinate,
                tools_id,
                &effective_held,
                stored.as_ref(),
                candidate,
            )?;
        }
        for context in &self.shipped_contexts {
            let coordinate = context.coordinate.as_str();
            let context_id = context.context_id.as_str();
            let shipped_context = &context.document;
            let after_tools_id = &context.tools_id;
            let stored = self
                .read_doc_in_txn(
                    txn,
                    gents_store::collection::Collection::AgentContext,
                    context_id,
                )
                .await?;
            let kept_live = match (&stored, self.drift) {
                (Some(live), gents_pack::pack::DriftPolicy::Keep) => {
                    gents_pack::pack::will_keep_live_document_in_txn(
                        txn,
                        &self.node_did,
                        coordinate,
                        gents_store::collection::Collection::AgentContext,
                        context_id,
                        live,
                        shipped_context,
                    )
                    .await?
                }
                _ => false,
            };
            if kept_live {
                continue;
            }
            let before_tools_id = stored
                .as_ref()
                .and_then(|doc| doc.get("tools_id"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty());
            if before_tools_id != after_tools_id.as_deref() {
                let before_tools = match before_tools_id {
                    Some(tid) => {
                        self.read_doc_in_txn(txn, gents_store::collection::Collection::Tools, tid)
                            .await?
                    }
                    None => None,
                };
                let after_tools = self
                    .effective_tools_in_txn(txn, after_tools_id.as_deref())
                    .await?;
                let effective_held = self.effective_held_grants(
                    coordinate,
                    declared_collections,
                    &live_records,
                    &live_owners_by_collection,
                );
                ops::reselection_keeps_grants(
                    &effective_held,
                    before_tools.as_ref(),
                    after_tools.as_ref(),
                )?;
                if let (Some(tid), Some(after_map)) =
                    (after_tools_id.as_deref(), after_tools.as_ref())
                {
                    self.record_pack_authorized_writes(
                        &mut disclosed,
                        coordinate,
                        tid,
                        &effective_held,
                        before_tools.as_ref(),
                        after_map,
                    )?;
                }
            }
        }
        for agent in &self.shipped_agents {
            let coordinate = agent.coordinate.as_str();
            let agent_did = agent.agent_did.as_str();
            let after_context_id = &agent.context_id;
            let stored = self
                .read_doc_in_txn(txn, gents_store::collection::Collection::Agent, agent_did)
                .await?;
            let kept_live = match (&stored, self.drift) {
                (Some(live), gents_pack::pack::DriftPolicy::Keep) => {
                    gents_pack::pack::will_keep_live_document_in_txn(
                        txn,
                        &self.node_did,
                        coordinate,
                        gents_store::collection::Collection::Agent,
                        agent_did,
                        live,
                        &agent.document,
                    )
                    .await?
                }
                _ => false,
            };
            if kept_live {
                continue;
            }
            let before_context_id = stored
                .as_ref()
                .and_then(|doc| doc.get("context_id"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty());
            if before_context_id != after_context_id.as_deref() {
                let before_tools = self
                    .stored_context_tools_in_txn(txn, before_context_id)
                    .await?;
                let after_tools = self
                    .effective_context_tools_in_txn(txn, after_context_id.as_deref())
                    .await?;
                let effective_held = self.effective_held_grants(
                    coordinate,
                    declared_collections,
                    &live_records,
                    &live_owners_by_collection,
                );
                ops::reselection_keeps_grants(
                    &effective_held,
                    before_tools.as_ref(),
                    after_tools.as_ref(),
                )?;
                if let Some(after_map) = after_tools.as_ref() {
                    let tid = after_map
                        .get("tools_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    self.record_pack_authorized_writes(
                        &mut disclosed,
                        coordinate,
                        tid,
                        &effective_held,
                        before_tools.as_ref(),
                        after_map,
                    )?;
                }
            }
        }
        for task in &self.shipped_tasks {
            if task.command.is_some() {
                anyhow::ensure!(
                    self.host_bash_write,
                    "pack Task {:?} carries Task.command, which requires host.bash write access",
                    task.task_id
                );
            }
            if !task.hooks.is_empty() {
                anyhow::ensure!(
                    self.host_bash_write,
                    "pack Task {:?} carries Task.hooks, which require host.bash write access",
                    task.task_id
                );
                let target_did = task.agent_did.trim();
                anyhow::ensure!(
                    !target_did.is_empty(),
                    "pack Task {:?} carries Task.hooks without naming a target Agent",
                    task.task_id
                );
                let shipped_agent = self
                    .shipped_agents
                    .iter()
                    .rev()
                    .find(|agent| agent.agent_did == target_did);
                let context_id = match shipped_agent {
                    Some(agent) => {
                        let mut kept_context_id = None;
                        if self.drift == gents_pack::pack::DriftPolicy::Keep {
                            if let Some(live) = self
                                .read_doc_in_txn(
                                    txn,
                                    gents_store::collection::Collection::Agent,
                                    target_did,
                                )
                                .await?
                            {
                                if gents_pack::pack::will_keep_live_document_in_txn(
                                    txn,
                                    &self.node_did,
                                    &agent.coordinate,
                                    gents_store::collection::Collection::Agent,
                                    target_did,
                                    &live,
                                    &agent.document,
                                )
                                .await?
                                {
                                    kept_context_id = Some(
                                        live.get("context_id")
                                            .and_then(Value::as_str)
                                            .filter(|id| !id.is_empty())
                                            .map(ToOwned::to_owned),
                                    );
                                }
                            }
                        }
                        kept_context_id.unwrap_or_else(|| agent.context_id.clone())
                    }
                    None => self
                        .read_doc_in_txn(
                            txn,
                            gents_store::collection::Collection::Agent,
                            target_did,
                        )
                        .await?
                        .and_then(|doc| {
                            doc.get("context_id")
                                .and_then(Value::as_str)
                                .filter(|id| !id.is_empty())
                                .map(ToOwned::to_owned)
                        }),
                };
                let effective_tools = self
                    .effective_context_tools_in_txn(txn, context_id.as_deref())
                    .await?
                    .ok_or_else(|| {
                        anyhow!(
                            "pack Task {:?} carries Task.hooks for Agent ({target_did}), which lacks host.bash write access",
                            task.task_id
                        )
                    })?;
                let tools: gents_documents::Tools = serde_json::from_value(
                    gents_documents::strip_tenant_metadata(&Value::Object(effective_tools)),
                )?;
                let target_allows_bash_write =
                    crate::surface::ResolvedToolSelection::from_document(&tools)
                        .is_ok_and(|selection| selection.permits_host_bash_write());
                anyhow::ensure!(
                    target_allows_bash_write,
                    "pack Task {:?} carries Task.hooks for Agent ({target_did}), which lacks host.bash write access",
                    task.task_id
                );
            }
        }
        Ok(disclosed
            .into_iter()
            .map(|((coordinate, tools_id), cols)| {
                let collections: Vec<String> = cols.into_iter().collect();
                json!({
                    "coordinate": coordinate,
                    "tools": tools_id,
                    "write_collections": collections,
                    "asks": format!("datastore.write_collections: {}", collections.join(", ")),
                })
            })
            .collect())
    }
}

impl gents_pack::pack::DocumentGraphGuard for PackGrantsGuard {
    fn check_in_txn<'a>(
        &'a self,
        txn: &'a gents_store::config_client::ConfigApplyTxn<'a>,
        declared_collections: &'a DeclaredCollectionsByPack,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(Self::check_in_txn(self, txn, declared_collections))
    }
}
