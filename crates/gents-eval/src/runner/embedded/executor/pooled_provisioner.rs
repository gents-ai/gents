use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use gents_documents::{
    collection_supports_tenant_id, DesiredStateApplyDocument, DesiredStateApplyPlan,
    InferenceSampling, PackConfig,
};
use gents_pack::pack::{
    digest_declared_assets, load_pack_install_config_with_provisioner, AgentProvisioner,
    InstalledVia, PackInstallOptions, PackManifest,
};
use gents_store::collection::Collection;
use gents_store::config_client::{ClientSigningCapability, ConfigAccess, NodePermission};
use gents_store::identity::{
    create_tenant, grant_shared_backend_to_tenant, KeyIdentity, NodeIdentity,
    TENANT_ENGINEER_NAC_PERMISSIONS,
};
use gents_tools::surface::tenant_ceiling::clamp_tools_to_tenant_ceiling;
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::{json, Value};

use super::install::{
    apply, bind_fixture_actors, bind_fixture_owner, create_document, desired, frozen_slot_bindings,
    install_schema, object, own, read_pack, trusted_fixture_schema, workspace_path,
};
use crate::runner::cluster::{
    authenticated_graphql_access, LeasedTenant, PooledTenantProvisioner, PooledWorkload,
    SharedWaveServer, TenantHandle, WaveBootstrapContext,
};
use crate::runner::executor::{InferenceBinding, TrialSpec};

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
        let mut installed_backends: BTreeMap<String, (Value, String)> = BTreeMap::new();
        let mut wave_prepared: Vec<(String, PreparedTenant)> =
            Vec::with_capacity(ctx.spec.trials.len());

        for spec in &ctx.spec.trials {
            let tenant_id = format!("tenant-{}", spec.trial_id);
            let prepared = provision_one_tenant(
                ctx,
                spec,
                &tenant_id,
                &node_admin_access,
                &runtime_nac_access,
                &planning_access,
                &mut installed_backends,
            )
            .await
            .with_context(|| {
                format!(
                    "provisioning pooled tenant {tenant_id} for trial {} in wave {}",
                    spec.trial_id, ctx.wave_id
                )
            })?;
            wave_prepared.push((spec.trial_id.clone(), prepared));
        }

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

async fn provision_one_tenant(
    ctx: &WaveBootstrapContext<'_>,
    spec: &TrialSpec,
    tenant_id: &str,
    node_admin_access: &ConfigAccess,
    runtime_nac_access: &ConfigAccess,
    planning_access: &ConfigAccess,
    installed_backends: &mut BTreeMap<String, (Value, String)>,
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
    anyhow::ensure!(
        spec.core_packs.is_empty() && spec.enabled_core_packs.is_empty(),
        "pooled tenant mode refuses core packs; route to Dedicated"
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
    clamp_pack_tools_to_tenant_ceiling(&mut config);

    let mut policy_app_collections = BTreeSet::new();
    for path in &manifest.schemas {
        let bytes = assets
            .get(path)
            .with_context(|| format!("pack has no schema asset {path:?}"))?;
        let sdl =
            std::str::from_utf8(bytes).with_context(|| format!("decoding pack schema {path:?}"))?;
        record_policy_collections(sdl, &mut policy_app_collections);
        install_schema(runtime_nac_access, sdl)
            .await
            .with_context(|| format!("installing pack schema {path:?}"))?;
    }

    // Tenant configuration documents (`Agent`, `Tools`, `AgentContext`,
    // `InferenceProfile`, `InferenceSampling`, ...) include `Agent` and `Tools`
    // whose creation triggers DefraDB's native source projection (requiring
    // `NacRelationAdd`, intentionally omitted from `TENANT_MEMBER_NAC_PERMISSIONS`).
    // Applying through the hosting custodian (`runtime_nac_access`, the same
    // custodian that owns `Tenant` in `create_tenant`) with `"tenant_id"`
    // parents every document strictly to `tenants:<tenant_doc_id>` and links
    // `Agent#administrator` only to `tenants#tenant_owner`.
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

    let policy_app_doc_ids = install_tenant_fixtures(
        &TenantFixtureContext {
            tenant_access: &tenant_access,
            runtime_nac_access,
            node_did,
            tenant_id,
            workspace: &workspace_root,
            manifest: &manifest,
            assets: &assets,
        },
        &fixtures,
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
    installed_backends: &mut BTreeMap<String, (Value, String)>,
) -> Result<(String, String)> {
    let mut backend = binding.backend.clone();
    own(&mut backend, "InferenceBackend", node_did)?;
    let requested_id = backend
        .get("backend_id")
        .and_then(Value::as_str)
        .context("pooled trial InferenceBackend has no backend_id")?
        .to_owned();

    let effective_id = match installed_backends.get(&requested_id) {
        Some((existing_value, existing_doc_id)) if *existing_value == backend => {
            return Ok((requested_id, existing_doc_id.clone()));
        }
        Some(_) => {
            let unique_id = format!("{requested_id}-{tenant_id}");
            object(&mut backend, "InferenceBackend")?
                .insert("backend_id".to_owned(), json!(unique_id));
            unique_id
        }
        None => requested_id,
    };

    let plan =
        DesiredStateApplyPlan::new(vec![desired(Collection::InferenceBackend, backend.clone())])?;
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

    installed_backends.insert(effective_id.clone(), (backend, backend_doc_id.clone()));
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
    for tools in &mut config.tools {
        *tools = clamp_tools_to_tenant_ceiling(tools);
    }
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
    tenant_access: &'a ConfigAccess,
    runtime_nac_access: &'a ConfigAccess,
    node_did: &'a str,
    tenant_id: &'a str,
    workspace: &'a Path,
    manifest: &'a PackManifest,
    assets: &'a BTreeMap<String, Vec<u8>>,
}

async fn install_tenant_fixtures(
    ctx: &TenantFixtureContext<'_>,
    fixtures: &crate::runner::executor::TrialFixtures,
    policy_app_collections: &mut BTreeSet<String>,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    for sdl in &fixtures.schemas {
        record_policy_collections(sdl, policy_app_collections);
        install_schema(ctx.runtime_nac_access, sdl)
            .await
            .context("installing pooled tenant fixture schema")?;
    }

    let mut configuration_docs: Vec<DesiredStateApplyDocument> = Vec::new();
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
                && gents_protocol::schemas::identity_policy_resource(collection.graphql_type())
                    == Some("configuration")
        }) {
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
