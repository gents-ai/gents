use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use gents_documents::inference_defaults::{DEFAULT_MAX_CONCURRENT, DEFAULT_MAX_QUEUE_DEPTH};
use gents_documents::{
    collection_supports_tenant_id, DesiredStateApplyDocument, DesiredStateApplyPlan,
    InferenceSampling, PackConfig, PluginToolRef, SkillDocument,
};
use gents_pack::pack::core_packs::{enabled_wiring, init_wiring, StarterBundle};
use gents_pack::pack::{
    declared_paths, digest_declared_assets, load_pack_config,
    load_pack_install_config_with_provisioner, AgentProvisioner, InstalledVia, PackInstallOptions,
    PackManifest,
};
use gents_pack::plugin::install::install_pack_plugins;
use gents_pack::plugin::Manifold;
use gents_session::surface_root::tenant_ceiling::{
    clamp_tools_to_tenant_ceiling, validate_tools_against_tenant_ceiling,
    ENGINEER_MAILBOX_SURFACE_ID,
};
use gents_store::collection::Collection;
use gents_store::config_client::{ClientSigningCapability, ConfigAccess, NodePermission};
use gents_store::identity::{
    create_tenant, grant_shared_backend_to_tenant, KeyIdentity, NodeIdentity,
    TENANT_ENGINEER_NAC_PERMISSIONS,
};
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::{json, Value};

use super::install::{
    apply, bind_fixture_actors, bind_fixture_owner, create_document, desired, frozen_slot_bindings,
    install_schema, object, own, read_pack, trusted_fixture_schema, workspace_path,
};
use crate::runner::cluster::wave::canonical_core_pack_profile;
use crate::runner::cluster::{
    authenticated_graphql_access, extract_conflict_surface_from_spec, ClusterError, LeasedTenant,
    PooledTenantProvisioner, PooledWorkload, SharedWaveServer, TenantHandle, WaveBootstrapContext,
};
use crate::runner::executor::{InferenceBinding, TrialSpec};

const TENANT_RUNTIME_POLICY_RESOURCES: &[&str] = &[
    "sessions",
    "delivered_requests",
    "session_interrupts",
    "goal_controls",
    "goal_receipts",
    "goal_policies",
    "request_retry_budgets",
    "children",
    "agent_children",
    "agent_memory",
    "agent_memory_facts",
];

fn tenant_runtime_query_collections() -> BTreeSet<String> {
    let mut collections: BTreeSet<String> = Collection::ALL
        .into_iter()
        .filter(|collection| collection_supports_tenant_id(*collection))
        .map(|collection| collection.graphql_type().to_owned())
        .collect();
    for (name, resource) in gents_protocol::schemas::IDENTITY_POLICY_BINDINGS {
        if TENANT_RUNTIME_POLICY_RESOURCES.contains(resource) {
            collections.insert((*name).to_owned());
        }
    }
    collections.insert(gents_protocol::schemas::MAILBOX_ITEM_NAME.to_owned());
    collections
}

#[derive(Default)]
struct PreparedCorePacks {
    plugins: Vec<PluginToolRef>,
    skills: Vec<SkillDocument>,
}

struct PreparedTenant {
    tenant_id: String,
    tenant_doc_id: String,
    tenant_user_identity: Arc<dyn NodeIdentity>,
    tenant_user_capability: ClientSigningCapability,
    agent_did: String,
    primary_agent_doc_id: Option<String>,
    installed_agent_dids: BTreeSet<String>,
    installed_trigger_ids: BTreeSet<String>,
    installed_session_ids: BTreeSet<String>,
    installed_request_ids: BTreeSet<String>,
    workspace_root: PathBuf,
    policy_app_collections: BTreeSet<String>,
    policy_app_doc_ids: BTreeMap<String, BTreeSet<String>>,
}

/// Production multi-tenant pooled provisioner.
///
/// Pre-provisions every trial in a conflict-free wave as an isolated `Tenant` +
/// `TenantUser` + pure-DB `TenantEngineer` (or non-admin tenant agent) on the
/// wave's bootstrap store before booting the ONE shared `gents runtime server`:
/// - Each tenant receives a fresh `KeyIdentity` with ZERO `nodes#*` grants and
///   ZERO `bypass-dac`.
/// - Shared node-level `InferenceBackendMetadata` is granted via
///   `grant_shared_backend_to_tenant` (`shared_inference_backends#uses`), never
///   exposing `BackendCredential`.
/// - Every tenant-scoped document (`Agent`, `Tools`, `AgentContext`,
///   `InferenceProfile`, `Task`, `Trigger`, `Schedule`, `EventSource`,
///   `DefaultAgentSelection`, etc.) is tagged with `"tenant_id"` and applied by
///   `TenantUser`, parenting it strictly to `tenants:<tenant_doc_id>`.
/// - Engineer `Tools` are clamped via `clamp_tools_to_tenant_ceiling`.
pub struct MultiTenantProvisioner {
    prepared: Mutex<RapidHashMap<(String, String), PreparedTenant>>,
}

impl Default for MultiTenantProvisioner {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiTenantProvisioner {
    pub fn new() -> Self {
        Self {
            prepared: Mutex::new(RapidHashMap::new()),
        }
    }

    fn prepared_guard(
        &self,
    ) -> std::sync::MutexGuard<'_, RapidHashMap<(String, String), PreparedTenant>> {
        self.prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl PooledTenantProvisioner for MultiTenantProvisioner {
    async fn prepare_wave_home(&self, ctx: &WaveBootstrapContext<'_>) -> Result<()> {
        let node_did = ctx.node_did;
        let node_admin_access = ctx.home.client_access(ctx.operator_identity.did())?;
        let runtime_nac_access =
            ConfigAccess::local_as(ctx.home.node.clone(), ::identity::Did::new(node_did)?);
        let planning_access = ConfigAccess::local_as(
            ctx.home.node.clone(),
            ::identity::Did::new(ctx.operator_identity.did())?,
        );
        let wave_core_packs = prepare_wave_core_packs(ctx)
            .await
            .with_context(|| format!("installing shared core packs for wave {}", ctx.wave_id))?;
        let mut installed_backends: BTreeMap<String, (Value, String)> = BTreeMap::new();
        let mut wave_agent_dids: BTreeSet<String> = BTreeSet::new();
        let mut wave_prepared: Vec<(String, PreparedTenant)> =
            Vec::with_capacity(ctx.spec.trials.len());

        for spec in &ctx.spec.trials {
            if spec.host_bash {
                return Err(ClusterError::TenantProvisionFailed {
                    trial_id: spec.trial_id.clone(),
                    detail: format!(
                        "pooled wave {} refuses trial {} with host_bash enabled",
                        ctx.wave_id, spec.trial_id
                    ),
                }
                .into());
            }
            let tenant_id = format!("tenant-{}", spec.trial_id);
            let prepared = provision_one_tenant(
                ctx,
                spec,
                &tenant_id,
                &wave_core_packs,
                &node_admin_access,
                &runtime_nac_access,
                &planning_access,
                &mut installed_backends,
                &mut wave_agent_dids,
            )
            .await
            .map_err(|error| ClusterError::TenantProvisionFailed {
                trial_id: spec.trial_id.clone(),
                detail: format!(
                    "provisioning pooled tenant {tenant_id} in wave {}: {error:#}",
                    ctx.wave_id
                ),
            })?;
            wave_prepared.push((spec.trial_id.clone(), prepared));
        }

        gents_store::config_client::reconcile_tool_permissions_as_node(
            &ctx.home.node,
            ctx.home.node_identity.as_ref(),
        )
        .await
        .with_context(|| {
            format!(
                "reconciling deferred tenant tool permissions for wave {}",
                ctx.wave_id
            )
        })?;

        let mut map = self.prepared_guard();
        for (trial_id, prepared) in wave_prepared {
            map.insert((ctx.wave_id.to_owned(), trial_id), prepared);
        }
        Ok(())
    }

    async fn lease_tenant(
        &self,
        server: &SharedWaveServer<'_>,
        spec: &TrialSpec,
        workload: PooledWorkload,
    ) -> Result<LeasedTenant> {
        let prepared = self
            .prepared_guard()
            .remove(&(server.wave_id.to_owned(), spec.trial_id.clone()))
            .with_context(|| {
                format!(
                    "pooled tenant for trial {} was not prepared in wave {}",
                    spec.trial_id, server.wave_id
                )
            })?;
        let tenant = TenantHandle::from_cluster(
            server.cluster,
            prepared.tenant_user_identity,
            prepared.tenant_user_capability,
            prepared.workspace_root.clone(),
        )?
        .with_tenant_id(prepared.tenant_id.clone());

        Ok(LeasedTenant {
            tenant_id: prepared.tenant_id,
            tenant_doc_id: prepared.tenant_doc_id,
            trial_id: spec.trial_id.clone(),
            tenant,
            agent_did: prepared.agent_did,
            primary_agent_doc_id: prepared.primary_agent_doc_id,
            installed_agent_dids: prepared.installed_agent_dids,
            installed_trigger_ids: prepared.installed_trigger_ids,
            installed_session_ids: prepared.installed_session_ids,
            installed_request_ids: prepared.installed_request_ids,
            workspace_root: prepared.workspace_root,
            pooled_workload: workload,
            policy_app_collections: prepared.policy_app_collections,
            policy_app_doc_ids: prepared.policy_app_doc_ids,
        })
    }

    async fn drain_tenant(
        &self,
        _server: &SharedWaveServer<'_>,
        _leased: &LeasedTenant,
    ) -> Result<()> {
        Ok(())
    }

    async fn cleanup_wave(&self, wave_id: &str) {
        self.prepared_guard()
            .retain(|(stored_wave, _), _| stored_wave != wave_id);
    }
}

#[allow(clippy::too_many_arguments)]
async fn provision_one_tenant(
    ctx: &WaveBootstrapContext<'_>,
    spec: &TrialSpec,
    tenant_id: &str,
    wave_core_packs: &PreparedCorePacks,
    node_admin_access: &ConfigAccess,
    runtime_nac_access: &ConfigAccess,
    planning_access: &ConfigAccess,
    installed_backends: &mut BTreeMap<String, (Value, String)>,
    wave_agent_dids: &mut BTreeSet<String>,
) -> Result<PreparedTenant> {
    let node_did = ctx.node_did;
    let base_dir = if spec.trial_dir.as_os_str().is_empty() {
        ctx.home.path().join("tenants").join(tenant_id)
    } else {
        spec.trial_dir.clone()
    };
    let workspace_root = base_dir.join("workspace");
    std::fs::create_dir_all(&workspace_root)
        .with_context(|| format!("creating {}", workspace_root.display()))?;

    let tenant_key_path = base_dir.join("tenant_user.key");
    let tenant_key = KeyIdentity::load_or_create(&tenant_key_path, None)
        .with_context(|| format!("creating tenant user key {}", tenant_key_path.display()))?;
    let tenant_user_capability = tenant_key.client_signing_capability()?;
    let tenant_user_identity: Arc<dyn NodeIdentity> = Arc::new(tenant_key);

    let created = create_tenant(
        node_admin_access,
        runtime_nac_access,
        node_did,
        tenant_id,
        &spec.trial_id,
        tenant_user_identity.did(),
        false,
    )
    .await
    .context("creating isolated tenant and active registration")?;

    let (effective_backend_id, backend_doc_id) = ensure_shared_backend(
        node_admin_access,
        node_did,
        tenant_id,
        &spec.inference,
        ctx.spec.effective_concurrency(),
        installed_backends,
    )
    .await?;
    grant_shared_backend_to_tenant(node_admin_access, &backend_doc_id, &created.tenant_doc_id)
        .await
        .context("granting shared inference backend use to tenant")?;

    let tenant_access = authenticated_graphql_access(
        ctx.home.graphql_endpoint(),
        tenant_user_identity.did(),
        &tenant_user_capability,
    )?;

    let (manifest, assets) = read_pack(&spec.pack_dir)?;
    let digest = digest_declared_assets(&manifest, |path| {
        assets
            .get(path)
            .map(Vec::as_slice)
            .with_context(|| format!("pack has no asset {path:?}"))
    })?;
    anyhow::ensure!(
        digest == spec.pack_digest,
        "pack digest mismatch: {} materialized as {digest}, but the run froze {}",
        spec.pack_dir.display(),
        spec.pack_digest
    );
    anyhow::ensure!(
        manifest.metadata.plugins.is_empty(),
        "pooled tenant mode refuses subject packs with plugins"
    );

    let provisioner = AgentProvisioner::local(&ctx.home.node, ctx.home.node_identity.as_ref());
    let bound = load_pack_install_config_with_provisioner(
        planning_access,
        &manifest,
        &PackInstallOptions {
            node_did: node_did.to_owned(),
        },
        &|path| {
            assets
                .get(path)
                .cloned()
                .with_context(|| format!("pack has no asset {path:?}"))
        },
        &crate::runner::freeze::pack::eval_pack_env_var,
        InstalledVia::Operator,
        Some(&provisioner),
    )
    .await?;

    let agent_did = bound
        .agent_bindings
        .get(&spec.agent_slot)
        .with_context(|| format!("pack has no installed agent slot {:?}", spec.agent_slot))?
        .agent_did
        .clone();

    let slots = frozen_slot_bindings(&manifest, &spec.inference, &spec.inference_slots)
        .context("binding pooled pack inference slots")?;
    let mut config = bound
        .bind_inference(&manifest, &slots)
        .context("applying pooled pack inference bindings")?;

    let mut pack_schemas = Vec::with_capacity(manifest.schemas.len());
    let mut policy_app_collections = BTreeSet::new();
    for path in &manifest.schemas {
        let bytes = assets
            .get(path)
            .with_context(|| format!("pack has no schema asset {path:?}"))?;
        let sdl =
            std::str::from_utf8(bytes).with_context(|| format!("decoding pack schema {path:?}"))?;
        pack_schemas.push(sdl.to_owned());
        record_policy_collections(sdl, &mut policy_app_collections);
        install_schema(runtime_nac_access, sdl)
            .await
            .with_context(|| format!("installing pack schema {path:?}"))?;
    }

    let query_allowlist = tenant_query_allowlist(spec, &pack_schemas);
    scope_pack_tools_defra_query(&mut config, &query_allowlist);
    clamp_pack_tools_to_tenant_ceiling(&mut config);
    attach_core_packs_to_tenant_config(&mut config, &agent_did, wave_core_packs)
        .context("wiring shared core packs onto pooled tenant config")?;
    clamp_pack_tools_to_tenant_ceiling(&mut config);

    // Base inference and pack configuration documents are applied through the
    // hosting custodian (`runtime_nac_access`, the custodian that owns `Tenant`
    // in `create_tenant`) with `"tenant_id"`, parenting every document strictly
    // to `tenants:<tenant_doc_id>` and linking `Agent#administrator` only to
    // `tenants#tenant_owner`. Trial-specific fixtures below apply as
    // `tenant_access`, with any deferred `Tools` NAC projections converged by
    // `reconcile_tool_permissions_as_node` before closing the wave bootstrap home.
    let inference_plan =
        tenant_inference_plan(&spec.inference, node_did, tenant_id, &effective_backend_id)?;
    apply(
        runtime_nac_access,
        "eval.pooled.install_inference",
        &inference_plan,
    )
    .await
    .context("installing tenant-scoped inference documents")?;

    let pack_plan = tenant_pack_plan(&config, tenant_id)?;
    apply(runtime_nac_access, "eval.pooled.install_pack", &pack_plan)
        .await
        .context("installing tenant-scoped pack documents")?;

    for binding in bound.agent_bindings.values() {
        let is_engineer = agent_is_engineer(&config, &binding.agent_did);
        if is_engineer {
            grant_nac_permissions(
                runtime_nac_access,
                &binding.agent_did,
                TENANT_ENGINEER_NAC_PERMISSIONS,
            )
            .await?;
            runtime_nac_access
                .transact_write("eval.pooled.provision_engineer_agent", |txn| {
                    let agent_did = &binding.agent_did;
                    Box::pin(async move {
                        gents_documents::provision_tenant_engineer(
                            txn, node_did, tenant_id, agent_did,
                        )
                        .await
                    })
                })
                .await
                .context("provisioning tenant engineer agent")?;
        } else {
            gents_store::identity::enroll_tenant_member(
                &ctx.home.node,
                &tenant_access,
                runtime_nac_access,
                node_did,
                tenant_id,
                &binding.agent_did,
                gents_store::identity::UserEnrollmentRole::Member,
            )
            .await
            .context("enrolling tenant agent as tenant member")?;
            runtime_nac_access
                .transact_write("eval.pooled.grant_agent_self_config", |txn| {
                    let agent_did = &binding.agent_did;
                    Box::pin(async move {
                        gents_documents::grant_selected_self_configuration(txn, node_did, agent_did)
                            .await
                    })
                })
                .await
                .context("granting selected self-configuration to tenant agent")?;
        }
        node_admin_access
            .add_actor_relationship(
                "InferenceBackendMetadata",
                &backend_doc_id,
                "uses",
                &::identity::Did::new(&binding.agent_did)?,
            )
            .await
            .context("granting shared backend use to tenant agent")?;
    }

    let mut default_sel = serde_json::to_value(gents_documents::DefaultAgentSelection::new(
        node_did, &agent_did,
    ))?;
    tag_tenant_id(
        &mut default_sel,
        Collection::DefaultAgentSelection,
        tenant_id,
    );
    apply(
        &tenant_access,
        "eval.pooled.select_agent",
        &DesiredStateApplyPlan::new(vec![desired(
            Collection::DefaultAgentSelection,
            default_sel,
        )])?,
    )
    .await
    .context("selecting tenant default agent")?;

    let primary_agent_doc_id = tenant_access
        .transact_readonly("eval.pooled.primary_agent_doc", |txn| {
            let agent_did = &agent_did;
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    gents_documents::read_desired_state_record_in_txn(
                        txn,
                        Collection::Agent,
                        node_did,
                        agent_did,
                    )
                    .await?
                    .map(|(doc_id, _)| doc_id),
                )
            })
        })
        .await?;

    let mut fixtures = spec.fixtures.clone();
    for fixture in &mut fixtures.documents {
        gents_pack::pack::bind_agent_references(&mut fixture.document, &bound.agent_bindings)?;
        fixture.document =
            bind_fixture_actors(&fixture.document, node_did, tenant_user_identity.did());
    }

    let enrolled_agent_dids: BTreeSet<String> = bound
        .agent_bindings
        .values()
        .map(|binding| binding.agent_did.clone())
        .collect();
    for did in &enrolled_agent_dids {
        anyhow::ensure!(
            wave_agent_dids.insert(did.clone()),
            "pooled wave agent_did {did} collides with a sibling tenant"
        );
    }

    let policy_app_doc_ids = install_tenant_fixtures(
        &TenantFixtureContext {
            home: ctx.home,
            tenant_access: &tenant_access,
            node_admin_access,
            runtime_nac_access,
            node_did,
            tenant_id,
            tenant_doc_id: &created.tenant_doc_id,
            backend_doc_id: &backend_doc_id,
            enrolled_agent_dids: &enrolled_agent_dids,
            workspace: &workspace_root,
            manifest: &manifest,
            assets: &assets,
            query_allowlist: &query_allowlist,
        },
        &fixtures,
        wave_agent_dids,
        &mut policy_app_collections,
    )
    .await?;

    let mut installed_agent_dids: BTreeSet<String> = bound
        .agent_bindings
        .values()
        .map(|binding| binding.agent_did.clone())
        .collect();
    installed_agent_dids.insert(agent_did.clone());
    let mut installed_trigger_ids: BTreeSet<String> = config
        .triggers
        .iter()
        .map(|trigger| trigger.trigger_id.clone())
        .collect();
    let mut installed_session_ids = BTreeSet::new();
    let mut installed_request_ids = BTreeSet::new();
    for fixture in &fixtures.documents {
        match fixture.collection.as_str() {
            "Agent" => {
                if let Some(id) = fixture.document["agent_did"].as_str() {
                    installed_agent_dids.insert(id.to_owned());
                }
            }
            "Trigger" => {
                if let Some(id) = fixture.document["trigger_id"].as_str() {
                    installed_trigger_ids.insert(id.to_owned());
                }
            }
            "AgentSession" => {
                if let Some(id) = fixture.document["session_id"].as_str() {
                    installed_session_ids.insert(id.to_owned());
                }
            }
            "AgentRequest" => {
                if let Some(id) = fixture.document["request_id"].as_str() {
                    installed_request_ids.insert(id.to_owned());
                }
            }
            _ => {}
        }
    }

    Ok(PreparedTenant {
        tenant_id: tenant_id.to_owned(),
        tenant_doc_id: created.tenant_doc_id,
        tenant_user_identity,
        tenant_user_capability,
        agent_did,
        primary_agent_doc_id,
        installed_agent_dids,
        installed_trigger_ids,
        installed_session_ids,
        installed_request_ids,
        workspace_root,
        policy_app_collections,
        policy_app_doc_ids,
    })
}

async fn ensure_shared_backend(
    node_admin_access: &ConfigAccess,
    node_did: &str,
    tenant_id: &str,
    binding: &InferenceBinding,
    wave_concurrency: usize,
    installed_backends: &mut BTreeMap<String, (Value, String)>,
) -> Result<(String, String)> {
    let mut normalized_backend = binding.backend.clone();
    own(&mut normalized_backend, "InferenceBackend", node_did)?;
    let requested_id = normalized_backend
        .get("backend_id")
        .and_then(Value::as_str)
        .context("pooled trial InferenceBackend has no backend_id")?
        .to_owned();

    let effective_id = match installed_backends.get(&requested_id) {
        Some((existing_normalized, existing_doc_id))
            if *existing_normalized == normalized_backend =>
        {
            return Ok((requested_id, existing_doc_id.clone()));
        }
        Some(_) => {
            anyhow::bail!(
                "pooled wave tenant {tenant_id} has conflicting InferenceBackend config for shared backend_id {requested_id:?}"
            );
        }
        None => requested_id,
    };

    let mut scaled_backend = normalized_backend.clone();
    scale_shared_backend_concurrency(&mut scaled_backend, wave_concurrency)?;
    let plan =
        DesiredStateApplyPlan::new(vec![desired(Collection::InferenceBackend, scaled_backend)])?;
    apply(node_admin_access, "eval.pooled.install_backend", &plan)
        .await
        .context("installing shared node-level inference backend")?;

    let backend_doc_id = node_admin_access
        .transact_readonly("eval.pooled.backend_doc", |txn| {
            let effective_id = &effective_id;
            Box::pin(async move {
                gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::InferenceBackend,
                    node_did,
                    effective_id,
                )
                .await?
                .map(|(doc_id, _)| doc_id)
                .with_context(|| {
                    format!(
                        "installed shared InferenceBackendMetadata {effective_id:?} unavailable"
                    )
                })
            })
        })
        .await?;

    installed_backends.insert(
        effective_id.clone(),
        (normalized_backend, backend_doc_id.clone()),
    );
    Ok((effective_id, backend_doc_id))
}

fn tenant_inference_plan(
    binding: &InferenceBinding,
    node_did: &str,
    tenant_id: &str,
    effective_backend_id: &str,
) -> Result<DesiredStateApplyPlan> {
    let mut backend = binding.backend.clone();
    own(&mut backend, "InferenceBackend", node_did)?;
    let wire = gents_inference::backends::registry::backend_fields(
        &serde_json::from_value(backend)
            .context("the trial's InferenceBackend document is invalid")?,
    );

    let mut sampling = match binding.sampling.clone() {
        Some(sampling) => sampling,
        None => serde_json::to_value(InferenceSampling {
            node_did: node_did.to_owned(),
            sampling_id: format!("{node_did}:default-sampling"),
            ..Default::default()
        })?,
    };
    own(&mut sampling, "InferenceSampling", node_did)?;
    if gents_inference::resolved::supports_sampling_seed(
        wire.backend_provider_kind,
        wire.openai_wire_api,
    ) {
        object(&mut sampling, "InferenceSampling")?.insert("seed".to_owned(), json!(binding.seed));
    }
    let sampling_id = sampling
        .get("sampling_id")
        .and_then(Value::as_str)
        .context("the trial's InferenceSampling document has no sampling_id")?
        .to_owned();
    tag_tenant_id(&mut sampling, Collection::InferenceSampling, tenant_id);

    let mut profile = binding.profile.clone();
    own(&mut profile, "InferenceProfile", node_did)?;
    let profile_obj = object(&mut profile, "InferenceProfile")?;
    profile_obj.insert("backend_id".to_owned(), json!(effective_backend_id));
    profile_obj.insert("sampling_id".to_owned(), json!(sampling_id));
    tag_tenant_id(&mut profile, Collection::InferenceProfile, tenant_id);

    let mut documents = Vec::new();
    for (collection, value) in [
        (Collection::InferenceRetryPolicy, &binding.retry_policy),
        (Collection::InferenceExecution, &binding.execution),
    ] {
        if let Some(value) = value {
            let mut value = value.clone();
            own(&mut value, collection.graphql_type(), node_did)?;
            tag_tenant_id(&mut value, collection, tenant_id);
            documents.push(desired(collection, value));
        }
    }
    documents.extend([
        desired(Collection::InferenceSampling, sampling),
        desired(Collection::InferenceProfile, profile),
    ]);
    DesiredStateApplyPlan::new(documents)
}

fn tenant_pack_plan(config: &PackConfig, tenant_id: &str) -> Result<DesiredStateApplyPlan> {
    let base = DesiredStateApplyPlan::from_pack_config(config)?;
    let tagged = base
        .documents()
        .iter()
        .cloned()
        .map(|mut doc| {
            tag_tenant_id(&mut doc.add, doc.collection, tenant_id);
            tag_tenant_id(&mut doc.update, doc.collection, tenant_id);
            doc
        })
        .collect::<Vec<_>>();
    DesiredStateApplyPlan::new(tagged)
}

fn tag_tenant_id(value: &mut Value, collection: Collection, tenant_id: &str) {
    if collection_supports_tenant_id(collection) {
        if let Some(obj) = value.as_object_mut() {
            obj.insert("tenant_id".to_owned(), json!(tenant_id));
        }
    }
}

fn clamp_pack_tools_to_tenant_ceiling(config: &mut PackConfig) {
    let stripped_target_ids: BTreeSet<String> = config
        .agent_targets
        .iter()
        .filter(|target| agent_is_engineer(config, &target.agent_did))
        .map(|target| target.target_id.clone())
        .collect();
    for tools in &mut config.tools {
        *tools = clamp_tools_to_tenant_ceiling(tools);
        if let Some(ds) = tools.datastore.as_mut() {
            if let Some(ids) = ds.datastore_tool_surface_ids.as_mut() {
                ids.retain(|id| id != ENGINEER_MAILBOX_SURFACE_ID);
            }
        }
        if let Some(agents) = tools.agents.as_mut() {
            agents
                .target_ids
                .retain(|id| !stripped_target_ids.contains(id));
        }
    }
    config
        .datastore_tool_surfaces
        .retain(|surface| surface.surface_id != ENGINEER_MAILBOX_SURFACE_ID);
    config
        .agent_targets
        .retain(|target| !stripped_target_ids.contains(&target.target_id));
}

fn agent_is_engineer(config: &PackConfig, agent_did: &str) -> bool {
    config.agents.iter().any(|agent| {
        agent.agent_did == agent_did
            && agent
                .tags
                .iter()
                .any(|tag| tag == gents_tools::builtin::self_config::ENGINEER_AGENT_TAG)
    })
}

async fn grant_nac_permissions(
    runtime_nac_access: &ConfigAccess,
    did: &str,
    permissions: &[NodePermission],
) -> Result<()> {
    let target = ::identity::Did::new(did)?;
    for permission in permissions {
        runtime_nac_access
            .grant_node_permission(&target, *permission)
            .await?;
    }
    Ok(())
}

fn record_policy_collections(sdl: &str, out: &mut BTreeSet<String>) {
    let Ok(schemas) = query::parse_sdl(sdl) else {
        return;
    };
    for schema in schemas {
        if !gents_store::schema::catalog::is_runtime_collection(&schema.name)
            && schema.policy.is_some()
        {
            out.insert(schema.name);
        }
    }
}

struct TenantFixtureContext<'a> {
    home: &'a gents_store::local::home::ServedHome,
    tenant_access: &'a ConfigAccess,
    node_admin_access: &'a ConfigAccess,
    runtime_nac_access: &'a ConfigAccess,
    node_did: &'a str,
    tenant_id: &'a str,
    tenant_doc_id: &'a str,
    backend_doc_id: &'a str,
    enrolled_agent_dids: &'a BTreeSet<String>,
    workspace: &'a Path,
    manifest: &'a PackManifest,
    assets: &'a BTreeMap<String, Vec<u8>>,
    query_allowlist: &'a [String],
}

fn clamp_tools_json_to_tenant_ceiling(document: &mut Value) -> Result<()> {
    let cleaned = gents_documents::strip_tenant_metadata(document);
    let tools: gents_documents::Tools = serde_json::from_value(cleaned)
        .context("decoding fixture Tools for tenant ceiling clamp")?;
    if validate_tools_against_tenant_ceiling(&tools).is_err() {
        let clamped = clamp_tools_to_tenant_ceiling(&tools);
        *document = serde_json::to_value(clamped)?;
    }
    Ok(())
}

fn json_agent_is_engineer(document: &Value) -> bool {
    document
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| {
            tags.iter().any(|tag| {
                tag.as_str() == Some(gents_tools::builtin::self_config::ENGINEER_AGENT_TAG)
            })
        })
}

async fn install_tenant_fixtures(
    ctx: &TenantFixtureContext<'_>,
    fixtures: &crate::runner::executor::TrialFixtures,
    wave_agent_dids: &mut BTreeSet<String>,
    policy_app_collections: &mut BTreeSet<String>,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    for sdl in &fixtures.schemas {
        record_policy_collections(sdl, policy_app_collections);
        install_schema(ctx.runtime_nac_access, sdl)
            .await
            .context("installing pooled tenant fixture schema")?;
    }

    let mut configuration_docs: Vec<DesiredStateApplyDocument> = Vec::new();
    let mut new_fixture_agents: BTreeMap<String, bool> = BTreeMap::new();
    let mut policy_app_doc_ids: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for fixture in &fixtures.documents {
        anyhow::ensure!(
            !fixture.expired_client_request
                && !fixture.session_agent_owned
                && fixture.session_readers.is_empty(),
            "pooled tenant mode refuses inherited-node/expired/agent-owned session fixtures"
        );
        let mut document = bind_fixture_owner(&fixture.document, ctx.node_did);
        if let Some(collection) = Collection::ALL.into_iter().find(|collection| {
            collection.graphql_type() == fixture.collection
                || (*collection == Collection::InferenceBackend
                    && fixture.collection == "InferenceBackend")
        }) {
            anyhow::ensure!(
                collection_supports_tenant_id(collection),
                "pooled tenant mode refuses node-scoped configuration fixture {}",
                fixture.collection
            );
            if collection == Collection::Tools {
                scope_tools_json_defra_query(&mut document, ctx.query_allowlist);
                clamp_tools_json_to_tenant_ceiling(&mut document)?;
            } else if collection == Collection::Agent {
                if let Some(agent_did) = document.get("agent_did").and_then(Value::as_str) {
                    if !ctx.enrolled_agent_dids.contains(agent_did) {
                        anyhow::ensure!(
                            wave_agent_dids.insert(agent_did.to_owned()),
                            "pooled fixture Agent {agent_did} collides with a sibling tenant's agent_did"
                        );
                        new_fixture_agents
                            .insert(agent_did.to_owned(), json_agent_is_engineer(&document));
                    }
                }
            }
            tag_tenant_id(&mut document, collection, ctx.tenant_id);
            configuration_docs.push(desired(collection, document));
            continue;
        }
        let schema =
            trusted_fixture_schema(ctx.manifest, ctx.assets, fixtures, &fixture.collection, &[])?;
        let doc_id = create_document(
            ctx.tenant_access,
            "eval.pooled.fixture_document",
            &fixture.collection,
            &document,
            Some(&schema),
        )
        .await?;
        if policy_app_collections.contains(&fixture.collection) {
            policy_app_doc_ids
                .entry(fixture.collection.clone())
                .or_default()
                .insert(doc_id);
        }
    }

    if !configuration_docs.is_empty() {
        let plan = DesiredStateApplyPlan::new(configuration_docs)
            .context("planning pooled tenant configuration fixtures")?;
        apply(
            ctx.tenant_access,
            "eval.pooled.fixture_configuration",
            &plan,
        )
        .await
        .context("applying pooled tenant configuration fixtures")?;
    }

    for (agent_did, is_engineer) in new_fixture_agents {
        let target = ::identity::Did::new(&agent_did)?;
        if let Some(agent_doc_id) = ctx
            .tenant_access
            .transact_readonly("eval.pooled.fixture_agent_doc", |txn| {
                let agent_did = &agent_did;
                let node_did = ctx.node_did;
                let tenant_id = ctx.tenant_id;
                Box::pin(async move {
                    Ok::<_, anyhow::Error>(
                        gents_documents::read_desired_state_record_scoped_in_txn(
                            txn,
                            Collection::Agent,
                            node_did,
                            tenant_id,
                            agent_did,
                        )
                        .await?
                        .map(|(doc_id, _)| doc_id),
                    )
                })
            })
            .await?
        {
            ctx.tenant_access
                .add_actor_relationship("Agent", &agent_doc_id, "config_writer", &target)
                .await
                .context("granting config_writer to fixture agent")?;
        }
        if is_engineer {
            grant_nac_permissions(
                ctx.runtime_nac_access,
                &agent_did,
                TENANT_ENGINEER_NAC_PERMISSIONS,
            )
            .await?;
            ctx.tenant_access
                .add_actor_relationship("Tenant", ctx.tenant_doc_id, "administrator", &target)
                .await
                .context("granting tenant administrator to fixture engineer agent")?;
        } else {
            gents_store::identity::enroll_tenant_member(
                &ctx.home.node,
                ctx.tenant_access,
                ctx.runtime_nac_access,
                ctx.node_did,
                ctx.tenant_id,
                &agent_did,
                gents_store::identity::UserEnrollmentRole::Member,
            )
            .await
            .context("enrolling fixture agent as tenant member")?;
        }
        ctx.node_admin_access
            .add_actor_relationship(
                "InferenceBackendMetadata",
                ctx.backend_doc_id,
                "uses",
                &target,
            )
            .await
            .context("granting shared backend use to fixture agent")?;
    }

    for file in &fixtures.files {
        let path = workspace_path(ctx.workspace, &file.path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&path, &file.contents)
            .with_context(|| format!("writing {}", path.display()))?;
    }

    Ok(policy_app_doc_ids)
}

async fn prepare_wave_core_packs(ctx: &WaveBootstrapContext<'_>) -> Result<PreparedCorePacks> {
    let (wave_core, wave_enabled) = resolve_wave_core_pack_profile(ctx)?;
    let bundle = StarterBundle::embedded();
    let enabled_set: BTreeSet<&str> = wave_enabled.iter().map(String::as_str).collect();
    for coordinate in &wave_enabled {
        let pack = bundle.by_coordinate(coordinate).with_context(|| {
            format!("pooled wave refuses non-starter enabled core pack {coordinate:?}")
        })?;
        anyhow::ensure!(
            !enabled_wiring(pack.profile).consent_dynamic,
            "pooled wave refuses opt-in dynamic core pack {coordinate:?}; route to Dedicated"
        );
    }

    let mut prepared = PreparedCorePacks::default();
    let mut seen_plugins: BTreeSet<String> = BTreeSet::new();
    let mut seen_skills: BTreeSet<String> = BTreeSet::new();
    let sealed = Manifold::sealed();

    let mut wave_packs: BTreeSet<&str> = wave_core.iter().map(String::as_str).collect();
    wave_packs.extend(wave_enabled.iter().map(String::as_str));

    for coordinate in wave_packs {
        let pack = bundle
            .by_coordinate(coordinate)
            .with_context(|| format!("pooled wave refuses non-starter core pack {coordinate:?}"))?;
        let wiring = if enabled_set.contains(pack.coordinate) {
            enabled_wiring(pack.profile)
        } else {
            init_wiring(pack.profile)
        };
        anyhow::ensure!(
            !wiring.consent_dynamic,
            "pooled wave refuses opt-in dynamic core pack {}; route to Dedicated",
            pack.coordinate
        );
        if !wiring.wired {
            continue;
        }
        let source = gents::core_packs::resolve(
            ctx.home.path(),
            pack.coordinate,
            ctx.core_pack_archives,
            None,
        )
        .await
        .with_context(|| format!("resolving shared core pack {}", pack.coordinate))?;
        let resolved = source.resolved_pack();
        let manifest = resolved.manifest();

        if !manifest.metadata.plugins.is_empty() {
            let mut plugin_assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            for path in declared_paths(manifest) {
                plugin_assets.insert(path.clone(), resolved.asset(&path)?.to_vec());
            }
            let home_path = ctx.home.path().to_path_buf();
            let manifest_clone = manifest.clone();
            let pack_digest = resolved.digest().to_owned();
            let installed = nuclei::task::spawn_blocking(move || {
                install_pack_plugins(
                    &home_path,
                    &manifest_clone,
                    &pack_digest,
                    |path| {
                        plugin_assets
                            .get(path)
                            .map(Vec::as_slice)
                            .with_context(|| format!("core pack missing asset {path:?}"))
                    },
                    true,
                )
            })
            .await
            .with_context(|| {
                format!(
                    "installing shared core pack plugins for {}",
                    pack.coordinate
                )
            })?;

            for plugin in installed {
                if !plugin_safe_for_tenant_engineer(&plugin, &sealed) {
                    tracing::debug!(
                        wave_id = %ctx.wave_id,
                        pack = %pack.coordinate,
                        plugin = %plugin.name,
                        "skipping host-effect or job core-pack plugin for TenantEngineer"
                    );
                    continue;
                }
                let plugin_coord = format!("{}/{}", plugin.namespace, plugin.name);
                if seen_plugins.insert(plugin_coord.clone()) {
                    prepared.plugins.push(PluginToolRef {
                        plugin: plugin_coord,
                        digest: Some(plugin.digest),
                        tool_calls: wiring.tool_calls,
                        input_fields: Vec::new(),
                        job: None,
                    });
                }
            }
        }

        if manifest.config.is_some() {
            let pack_config = load_pack_config(
                manifest,
                &PackInstallOptions {
                    node_did: ctx.node_did.to_owned(),
                },
                &|path| Ok(resolved.asset(path)?.to_vec()),
                &crate::runner::freeze::pack::eval_pack_env_var,
            )
            .with_context(|| format!("loading config from shared core pack {}", pack.coordinate))?;
            for skill in pack_config.skills {
                if seen_skills.insert(skill.skill_id.clone()) {
                    prepared.skills.push(skill);
                }
            }
        }
    }

    Ok(prepared)
}

fn resolve_wave_core_pack_profile(
    ctx: &WaveBootstrapContext<'_>,
) -> Result<(Vec<String>, Vec<String>)> {
    let profile = if ctx.spec.core_packs.is_empty()
        && ctx.spec.enabled_core_packs.is_empty()
        && !ctx.spec.trials.is_empty()
    {
        canonical_core_pack_profile(
            &ctx.spec.trials[0].core_packs,
            &ctx.spec.trials[0].enabled_core_packs,
        )
    } else {
        canonical_core_pack_profile(&ctx.spec.core_packs, &ctx.spec.enabled_core_packs)
    };
    for trial in &ctx.spec.trials {
        let trial_profile =
            canonical_core_pack_profile(&trial.core_packs, &trial.enabled_core_packs);
        anyhow::ensure!(
            trial_profile == profile,
            "pooled wave {} mixes core pack profiles: wave={:?}, trial {}={:?}",
            ctx.wave_id,
            profile,
            trial.trial_id,
            trial_profile
        );
    }
    Ok(profile)
}

fn plugin_safe_for_tenant_engineer(
    installed: &gents_pack::plugin::store::InstalledPlugin,
    sealed: &Manifold,
) -> bool {
    let ceiling = installed.ceiling();
    !installed.declaration.job.0
        && installed.declaration.service.is_none()
        && installed.declaration.bind_dir.is_none()
        && !ceiling.child_process
        && ceiling.fs == sealed.fs
        && ceiling.env == sealed.env
}

fn surface_tool_names_in_pack(config: &PackConfig, tools: &gents_documents::Tools) -> Vec<String> {
    let Some(ids) = tools
        .datastore
        .as_ref()
        .and_then(|datastore| datastore.datastore_tool_surface_ids.as_deref())
        .filter(|ids| !ids.is_empty())
    else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for id in ids {
        let Some(surface) = config
            .datastore_tool_surfaces
            .iter()
            .find(|surface| surface.surface_id == *id && surface.enabled)
        else {
            continue;
        };
        for entry in surface.entries.as_deref().unwrap_or(&[]) {
            let name = entry.tool_name();
            if !names.iter().any(|existing| existing == name) {
                names.push(name.to_owned());
            }
        }
    }
    names
}

fn attach_core_packs_to_tenant_config(
    config: &mut PackConfig,
    agent_did: &str,
    core_packs: &PreparedCorePacks,
) -> Result<()> {
    if core_packs.skills.is_empty() && core_packs.plugins.is_empty() {
        return Ok(());
    }
    let mut existing_skills: BTreeSet<String> =
        config.skills.iter().map(|s| s.skill_id.clone()).collect();
    for skill in &core_packs.skills {
        if existing_skills.insert(skill.skill_id.clone()) {
            config.skills.push(skill.clone());
        }
    }
    let context_id = config
        .agents
        .iter()
        .find(|agent| agent.agent_did == agent_did)
        .and_then(|agent| agent.context_id.clone())
        .with_context(|| {
            format!(
                "pooled agent {agent_did} has no context_id to attach shared core-pack skills/plugins"
            )
        })?;
    let context = config
        .contexts
        .iter_mut()
        .find(|context| context.context_id == context_id)
        .with_context(|| {
            format!(
                "pooled agent {agent_did} references missing AgentContext {context_id:?} while wiring shared core packs"
            )
        })?;
    for skill in &core_packs.skills {
        if !context.skill_ids.iter().any(|id| id == &skill.skill_id) {
            context.skill_ids.push(skill.skill_id.clone());
        }
    }
    if core_packs.plugins.is_empty() {
        return Ok(());
    }
    let tools_id = context.tools_id.clone().with_context(|| {
        format!(
            "pooled agent {agent_did} context {context_id:?} has no tools_id to wire shared core-pack plugins"
        )
    })?;
    let tools_index = config
        .tools
        .iter()
        .position(|tools| tools.tools_id == tools_id)
        .with_context(|| {
            format!(
                "pooled agent {agent_did} context {context_id:?} references missing Tools {tools_id:?} while wiring shared core-pack plugins"
            )
        })?;
    let surface_tools = surface_tool_names_in_pack(config, &config.tools[tools_index]);
    let tools = &mut config.tools[tools_index];
    let before = tools.clone();
    let plugins = tools
        .integrations
        .get_or_insert_with(Default::default)
        .plugins
        .get_or_insert_with(Vec::new);
    for core_plugin in &core_packs.plugins {
        if let Some(existing) = plugins
            .iter_mut()
            .find(|entry| entry.plugin == core_plugin.plugin)
        {
            *existing = core_plugin.clone();
        } else {
            plugins.push(core_plugin.clone());
        }
    }
    tools.list_hidden_after_wiring_with_surface_tools(&before, &surface_tools, &surface_tools);
    tools.validate()?;
    Ok(())
}

fn tenant_query_allowlist(spec: &TrialSpec, pack_schemas: &[String]) -> Vec<String> {
    let mut allowed = tenant_runtime_query_collections();
    let surface = extract_conflict_surface_from_spec(spec, pack_schemas);
    allowed.extend(surface.app_collections);
    allowed.into_iter().collect()
}

fn scope_pack_tools_defra_query(config: &mut PackConfig, allowlist: &[String]) {
    if allowlist.is_empty() {
        return;
    }
    for tools in &mut config.tools {
        if let Some(datastore) = tools.datastore.as_mut() {
            if datastore.enable_defra_query == Some(true)
                && datastore
                    .defra_query_collections
                    .as_ref()
                    .is_none_or(Vec::is_empty)
            {
                datastore.defra_query_collections = Some(allowlist.to_vec());
            }
        }
    }
}

fn scope_tools_json_defra_query(document: &mut Value, allowlist: &[String]) {
    if allowlist.is_empty() {
        return;
    }
    let Some(datastore) = document.get_mut("datastore").and_then(Value::as_object_mut) else {
        return;
    };
    let enabled = datastore.get("enable_defra_query").and_then(Value::as_bool) == Some(true);
    let empty_allowlist = datastore
        .get("defra_query_collections")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    if enabled && empty_allowlist {
        datastore.insert("defra_query_collections".to_owned(), json!(allowlist));
    }
}

pub(crate) fn scaled_shared_backend_max_concurrent(
    base_per_trial: Option<i64>,
    wave_concurrency: usize,
) -> i64 {
    let active_trials = i64::try_from(wave_concurrency.max(1)).unwrap_or(i64::MAX);
    let per_trial = base_per_trial
        .filter(|&value| value > 0)
        .unwrap_or(DEFAULT_MAX_CONCURRENT)
        .max(1);
    per_trial.saturating_mul(active_trials)
}

pub(super) fn scale_shared_backend_concurrency(
    backend: &mut Value,
    wave_concurrency: usize,
) -> Result<()> {
    let obj = object(backend, "InferenceBackend")?;
    let active_trials = i64::try_from(wave_concurrency.max(1)).unwrap_or(i64::MAX);
    let base_per_trial = obj.get("max_concurrent").and_then(Value::as_i64);
    let scaled = scaled_shared_backend_max_concurrent(base_per_trial, wave_concurrency);
    obj.insert("max_concurrent".to_owned(), json!(scaled));
    match obj.get("max_queue_depth").and_then(Value::as_i64) {
        Some(0) => {}
        Some(existing) if existing > 0 => {
            obj.insert(
                "max_queue_depth".to_owned(),
                json!(existing.saturating_mul(active_trials)),
            );
        }
        Some(_) => {}
        None if active_trials > 1 => {
            obj.insert(
                "max_queue_depth".to_owned(),
                json!(DEFAULT_MAX_QUEUE_DEPTH.saturating_mul(active_trials)),
            );
        }
        None => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_documents::{BuiltInTools, DatastoreTools, SelfConfigTools, Tools};

    #[test]
    fn shared_backend_max_concurrent_scales_with_wave_concurrency() {
        assert_eq!(
            scaled_shared_backend_max_concurrent(None, 1),
            DEFAULT_MAX_CONCURRENT
        );
        assert_eq!(
            scaled_shared_backend_max_concurrent(None, 2),
            scaled_shared_backend_max_concurrent(Some(DEFAULT_MAX_CONCURRENT), 2)
        );
        assert_eq!(
            scaled_shared_backend_max_concurrent(None, 16),
            DEFAULT_MAX_CONCURRENT * 16
        );
        assert_eq!(scaled_shared_backend_max_concurrent(Some(2), 8), 16);
        assert_eq!(scaled_shared_backend_max_concurrent(Some(1), 16), 16);

        let mut backend = json!({
            "backend_id": "b1",
            "name": "B1",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:8080/v1",
            "auth": { "kind": "unauthenticated" }
        });
        scale_shared_backend_concurrency(&mut backend, 16).unwrap();
        assert_eq!(
            backend["max_concurrent"],
            json!(DEFAULT_MAX_CONCURRENT * 16)
        );
        assert_eq!(
            backend["max_queue_depth"],
            json!(DEFAULT_MAX_QUEUE_DEPTH * 16)
        );

        let mut fail_fast = json!({
            "backend_id": "b2",
            "name": "B2",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:8080/v1",
            "auth": { "kind": "unauthenticated" },
            "max_concurrent": 2,
            "max_queue_depth": 0
        });
        scale_shared_backend_concurrency(&mut fail_fast, 8).unwrap();
        assert_eq!(fail_fast["max_concurrent"], json!(16));
        assert_eq!(fail_fast["max_queue_depth"], json!(0));

        let mut bounded_queue = json!({
            "backend_id": "b3",
            "name": "B3",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:8080/v1",
            "auth": { "kind": "unauthenticated" },
            "max_concurrent": 1,
            "max_queue_depth": 5
        });
        scale_shared_backend_concurrency(&mut bounded_queue, 4).unwrap();
        assert_eq!(bounded_queue["max_concurrent"], json!(4));
        assert_eq!(bounded_queue["max_queue_depth"], json!(20));
    }

    #[test]
    fn tenant_runtime_query_collections_match_real_schema_and_exclude_node_and_secret_collections()
    {
        let collections = tenant_runtime_query_collections();
        assert!(collections.contains("Agent"));
        assert!(collections.contains("AgentSessionGoalControl"));
        assert!(collections.contains("GoalStopPolicy"));
        assert!(collections.contains("AgentSessionGoalReceipt"));
        assert!(collections.contains("AgentMemory"));
        assert!(collections.contains("AgentMemoryProblem"));
        assert!(collections.contains("MailboxItem"));
        for forbidden in [
            "Node",
            "BackendCredential",
            "OAuthCredential",
            "PackSecret",
            "Tenant",
            "TenantRegistration",
            "InferenceBackend",
            "ToolServiceRegistry",
            "WorkspaceRoot",
            "PackInstallation",
            "GoalControl",
            "GoalPolicy",
            "GoalReceipt",
            "AgentMemoryFact",
        ] {
            assert!(
                !collections.contains(forbidden),
                "unexpected collection {forbidden:?} in tenant_runtime_query_collections"
            );
        }
        for name in &collections {
            assert!(
                gents_store::schema::catalog::is_runtime_collection(name),
                "derived tenant query collection {name:?} is not a real runtime collection"
            );
        }
    }

    #[test]
    fn core_pack_skills_and_pinned_plugins_survive_tenant_tools_ceiling_clamp_and_hide_script_tools(
    ) {
        let mut config = PackConfig {
            agents: vec![serde_json::from_value(json!({
                "agent_did": "did:key:eng",
                "node_did": "did:key:node",
                "creation_nonce": "nonce-1",
                "context_id": "eng-ctx",
                "inference_profile_id": "prof-1",
                "enabled": true,
                "tags": [gents_tools::builtin::self_config::ENGINEER_AGENT_TAG]
            }))
            .unwrap()],
            contexts: vec![serde_json::from_value(json!({
                "context_id": "eng-ctx",
                "node_did": "did:key:node",
                "tools_id": "eng-tools"
            }))
            .unwrap()],
            tools: vec![Tools {
                tools_id: "eng-tools".to_owned(),
                node_did: "did:key:node".to_owned(),
                built_ins: Some(BuiltInTools {
                    enable_session_history_tool: Some(true),
                    enable_memory_tool: Some(true),
                    ..Default::default()
                }),
                datastore: Some(DatastoreTools {
                    enable_defra_query: Some(true),
                    datastore_tool_surface_ids: Some(vec![
                        "engineer-mailbox".to_owned(),
                        "tenant-orders".to_owned(),
                    ]),
                    ..Default::default()
                }),
                self_config: Some(SelfConfigTools {
                    enable_self_config: Some(true),
                    self_config_categories: Some(vec![
                        "agent".to_owned(),
                        "tools".to_owned(),
                        "automation".to_owned(),
                        "policy".to_owned(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            datastore_tool_surfaces: vec![
                serde_json::from_value(json!({
                    "surface_id": "engineer-mailbox",
                    "node_did": "did:key:node",
                    "enabled": true
                }))
                .unwrap(),
                serde_json::from_value(json!({
                    "surface_id": "tenant-orders",
                    "node_did": "did:key:node",
                    "enabled": true
                }))
                .unwrap(),
            ],
            agent_targets: vec![
                serde_json::from_value(json!({
                    "target_id": "lead-engineer-target",
                    "node_did": "did:key:node",
                    "target_node_did": "did:key:node",
                    "agent_did": "did:key:eng",
                    "name": "engineer"
                }))
                .unwrap(),
                serde_json::from_value(json!({
                    "target_id": "specialist",
                    "node_did": "did:key:node",
                    "target_node_did": "did:key:node",
                    "agent_did": "did:key:specialist",
                    "name": "specialist"
                }))
                .unwrap(),
            ],
            ..Default::default()
        };
        let expected_digest =
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let core_packs = PreparedCorePacks {
            plugins: vec![PluginToolRef {
                plugin: "gents/script".to_owned(),
                digest: Some(expected_digest.to_owned()),
                tool_calls: true,
                input_fields: Vec::new(),
                job: None,
            }],
            skills: vec![serde_json::from_value(json!({
                "skill_id": "gents::pack_authoring",
                "node_did": "did:key:node",
                "name": "pack_authoring",
                "description": "Build packs",
                "instructions": "Follow rules"
            }))
            .unwrap()],
        };

        scope_pack_tools_defra_query(&mut config, &["Agent".to_owned(), "Order".to_owned()]);
        clamp_pack_tools_to_tenant_ceiling(&mut config);
        attach_core_packs_to_tenant_config(&mut config, "did:key:eng", &core_packs).unwrap();
        clamp_pack_tools_to_tenant_ceiling(&mut config);

        assert_eq!(config.skills.len(), 1);
        assert_eq!(config.contexts[0].skill_ids, vec!["gents::pack_authoring"]);
        let clamped_tools = &config.tools[0];
        let plugins = clamped_tools
            .integrations
            .as_ref()
            .and_then(|i| i.plugins.as_ref())
            .expect("pinned gents/script plugin must survive tenant ceiling clamp");
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].plugin, "gents/script");
        assert_eq!(plugins[0].digest.as_deref(), Some(expected_digest));
        assert!(plugins[0].tool_calls);
        let ds = clamped_tools.datastore.as_ref().unwrap();
        assert_eq!(ds.enable_defra_query, Some(true));
        assert_eq!(
            ds.defra_query_collections.as_deref(),
            Some(&["Agent".to_owned(), "Order".to_owned()][..])
        );
        assert!(
            clamped_tools
                .hidden_tool_names
                .iter()
                .any(|name| name == "db"),
            "wiring gents/script must apply presentation hiding identically to dedicated wiring: {:?}",
            clamped_tools.hidden_tool_names
        );
        assert_eq!(
            ds.datastore_tool_surface_ids.as_deref(),
            Some(&["tenant-orders".to_owned()][..]),
            "engineer-mailbox surface ID must be stripped from Tools.datastore"
        );
        assert_eq!(
            config
                .datastore_tool_surfaces
                .iter()
                .map(|surface| surface.surface_id.as_str())
                .collect::<Vec<_>>(),
            vec!["tenant-orders"],
            "engineer-mailbox surface must be stripped while tenant surfaces remain"
        );
        assert_eq!(
            config
                .agent_targets
                .iter()
                .map(|target| target.target_id.as_str())
                .collect::<Vec<_>>(),
            vec!["specialist"],
            "only targets pointing to the Engineer agent must be stripped: {:?}",
            config.agent_targets
        );
    }

    #[test]
    fn attach_core_packs_fails_explicitly_when_agent_lacks_tools_for_plugins() {
        let mut config = PackConfig {
            agents: vec![serde_json::from_value(json!({
                "agent_did": "did:key:eng",
                "node_did": "did:key:node",
                "creation_nonce": "nonce-1",
                "context_id": "eng-ctx",
                "inference_profile_id": "prof-1",
                "enabled": true,
                "tags": [gents_tools::builtin::self_config::ENGINEER_AGENT_TAG]
            }))
            .unwrap()],
            contexts: vec![serde_json::from_value(json!({
                "context_id": "eng-ctx",
                "node_did": "did:key:node"
            }))
            .unwrap()],
            ..Default::default()
        };
        let core_packs = PreparedCorePacks {
            plugins: vec![PluginToolRef {
                plugin: "gents/script".to_owned(),
                digest: Some("sha256:deadbeef".to_owned()),
                tool_calls: true,
                input_fields: Vec::new(),
                job: None,
            }],
            skills: Vec::new(),
        };
        let err = attach_core_packs_to_tenant_config(&mut config, "did:key:eng", &core_packs)
            .expect_err("missing tools_id must fail instead of silently dropping plugins");
        assert!(err.to_string().contains("no tools_id"), "{err:#}");
    }

    #[test]
    fn plugin_safe_for_tenant_engineer_rejects_bind_dir_plugins_even_when_fs_sealed() {
        let sealed = Manifold::sealed();
        let bind_dir_plugin: gents_pack::plugin::store::InstalledPlugin =
            serde_json::from_value(json!({
                "namespace": "gents",
                "name": "data_tables",
                "version": "1.0.0",
                "digest": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "language": "rust",
                "declaration": {
                    "name": "data_tables",
                    "description": "Read host CSV/TSV files",
                    "artifact": "plugins/data_tables.afb",
                    "language": "rust",
                    "input_schema": { "type": "object" },
                    "bind_dir": {
                        "input_field": "path",
                        "description": "Directory to read",
                        "access": "read"
                    }
                }
            }))
            .expect("deserialize bind_dir InstalledPlugin");
        assert_eq!(bind_dir_plugin.ceiling().fs, sealed.fs);
        assert!(
            !plugin_safe_for_tenant_engineer(&bind_dir_plugin, &sealed),
            "call-bound host directory plugins (`bind_dir`) must never be wired onto TenantEngineer"
        );

        let sealed_db_plugin: gents_pack::plugin::store::InstalledPlugin =
            serde_json::from_value(json!({
                "namespace": "gents",
                "name": "script",
                "version": "1.0.0",
                "digest": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "language": "rust",
                "declaration": {
                    "name": "script",
                    "description": "Pure sandbox script plugin",
                    "artifact": "plugins/script.afb",
                    "language": "rust",
                    "input_schema": { "type": "object" }
                }
            }))
            .expect("deserialize sealed InstalledPlugin");
        assert!(
            plugin_safe_for_tenant_engineer(&sealed_db_plugin, &sealed),
            "sealed plugins without bind_dir/job/service/fs/env remain safe for TenantEngineer"
        );
    }

    #[test]
    fn clamp_tools_json_to_tenant_ceiling_strips_forbidden_capabilities_and_keeps_scoped_query() {
        let mut doc = json!({
            "tools_id": "fixture-tools",
            "node_did": "did:key:node",
            "host": {
                "bash": { "mode": "Unrestricted" }
            },
            "agents": {
                "enabled": true,
                "target_ids": ["t1"]
            },
            "datastore": {
                "enable_defra_query": true
            },
            "built_ins": {
                "enable_goal_tools": true,
                "enable_goal_creation": true,
                "enable_schema_tool": true,
                "enable_p2p_tool": true,
                "enable_p2p_mutations": true
            },
            "self_config": {
                "enable_self_config": true,
                "self_config_categories": ["agent", "tools", "node", "pack"],
                "enable_pack_install": true
            }
        });
        scope_tools_json_defra_query(&mut doc, &["Agent".to_owned(), "WatchdogAlert".to_owned()]);
        clamp_tools_json_to_tenant_ceiling(&mut doc).unwrap();
        assert!(doc.get("host").is_none_or(Value::is_null), "{doc}");
        assert!(doc.get("agents").is_none_or(Value::is_null), "{doc}");
        assert_eq!(doc["datastore"]["enable_defra_query"], json!(true));
        assert_eq!(
            doc["datastore"]["defra_query_collections"],
            json!(["Agent", "WatchdogAlert"])
        );
        assert_eq!(doc["built_ins"]["enable_goal_tools"], json!(true));
        assert_eq!(doc["built_ins"]["enable_goal_creation"], json!(true));
        assert_eq!(doc["built_ins"]["enable_schema_tool"], json!(false));
        assert_eq!(doc["built_ins"]["enable_p2p_tool"], json!(false));
        assert_eq!(doc["built_ins"]["enable_p2p_mutations"], json!(false));
        assert_eq!(doc["self_config"]["enable_pack_install"], json!(false));
        assert_eq!(
            doc["self_config"]["self_config_categories"],
            json!(["agent", "tools"])
        );
    }
}
