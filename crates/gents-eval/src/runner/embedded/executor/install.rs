mod expired_request;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::runner::embedded::home::EmbeddedHome;
use crate::runner::executor::{InferenceBinding, Isolation, TrialFixtures, TrialSpec};
use gents_documents::apply_desired_state_plan;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_documents::{InferenceSampling, PackConfig};
use gents_pack::pack::{
    declared_paths, digest_declared_assets, install_pack_documents,
    install_pack_documents_with_plugins, load_pack_install_config_with_provisioner,
    DocumentGraphPolicy, DriftPolicy, InstallTarget, InstalledVia, PackChangeError, PackIdentity,
    PackInferenceBindings, PackInstallOptions, PackManifest, ShippedPlugins,
};
use gents_pack::plugin::store::StoreWriter;
use gents_store::graphql::validate_collection_identifier;
use gents_store::{collection::Collection, config_client::ConfigAccess};

#[derive(Clone, Debug, Default)]
pub(in crate::runner::embedded) struct InstalledTrial {
    pub(in crate::runner::embedded) agent_did: String,
    pub(in crate::runner::embedded) agent_dids: BTreeSet<String>,
    pub(in crate::runner::embedded) trigger_ids: BTreeSet<String>,
    pub(in crate::runner::embedded) session_ids: BTreeSet<String>,
    pub(in crate::runner::embedded) request_ids: BTreeSet<String>,
}

pub(super) async fn install(
    spec: &TrialSpec,
    home: &EmbeddedHome,
    workspace: &Path,
    core_pack_archives: gents::core_packs::Archives<'_>,
    isolation: Isolation,
) -> Result<InstalledTrial> {
    install_with_runtime_workspace(
        spec,
        home,
        workspace,
        workspace,
        core_pack_archives,
        isolation,
    )
    .await
}

pub(super) async fn install_with_runtime_workspace(
    spec: &TrialSpec,
    home: &EmbeddedHome,
    host_workspace: &Path,
    runtime_workspace: &Path,
    core_pack_archives: gents::core_packs::Archives<'_>,
    isolation: Isolation,
) -> Result<InstalledTrial> {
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
    crate::runner::freeze::pack::refuse_plugin_host_reach(&manifest, isolation)?;
    if gents_pack::pack::validate_manifest(&manifest.name, &manifest).is_ok() {
        let pack_store = gents_pack::pack::store::PackStore::new(home.path());
        if !pack_store.contains(&digest)? {
            let mut packed = Vec::new();
            gents_pack::pack::archive::write_pack_files(&assets, &mut packed)
                .context("packing trial subject pack into the node store")?;
            pack_store
                .import(packed.as_slice(), Some(&digest))
                .context("importing trial subject pack into the node store")?;
        }
    }

    let node_did = home.did().to_string();
    let evaluator = home.evaluator(&spec.evaluator_did)?;
    let schema_access = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(&node_did)?);
    // The evaluator is the User that creates the throwaway trial node, so it is
    // that node's init User (`Recipient.initUser`): the native admin whose
    // client key installs the pack, including the Tools projections that stage
    // schema authority an enrolled User may not grant.
    gents_store::identity::GrantSet::for_recipient(gents_store::identity::Recipient::InitUser)
        .grant_direct(&schema_access, &::identity::Did::new(&spec.evaluator_did)?)
        .await
        .context("granting the evaluator the trial node's household ownership")?;
    let planning_access = ConfigAccess::local_as(
        home.node.clone(),
        ::identity::Did::new(spec.evaluator_did.clone())?,
    );
    let access = home.client_access(&spec.evaluator_did)?;
    // Agent bindings are authorized against the runtime's Node document, which
    // must exist before the pack configuration is planned. The evaluator creates
    // it here; the full trial node configuration is applied after planning.
    apply(
        &access,
        "eval.trial.bootstrap_node",
        &DesiredStateApplyPlan::new(vec![desired(
            Collection::Node,
            json!({ "node_did": node_did }),
        )])?,
    )
    .await
    .context("bootstrapping the evaluator-owned trial node")?;
    let provisioner =
        gents_pack::pack::AgentProvisioner::local(&home.node, home.node_identity.as_ref());
    let config = load_pack_install_config_with_provisioner(
        &planning_access,
        &manifest,
        &PackInstallOptions {
            node_did: node_did.clone(),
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
    let mut identity = PackIdentity::new(&manifest, &digest, Vec::new());
    identity.installation_doc_id = config.installation_doc_id.clone();
    identity.agent_bindings = config.agent_bindings.clone();
    let agent_did = config
        .agent_bindings
        .get(&spec.agent_slot)
        .with_context(|| format!("pack has no installed agent slot {:?}", spec.agent_slot))?
        .agent_did
        .clone();
    for binding in identity.agent_bindings.values() {
        grant_trial_operations(home, &binding.agent_did).await?;
    }
    const BINDING_SLOTS: &str = "binding the pack's inference slots to the frozen profile";
    let slots = frozen_slot_bindings(&manifest, &spec.inference, &spec.inference_slots)
        .context(BINDING_SLOTS)?;
    let config = config
        .bind_inference(&manifest, &slots)
        .context(BINDING_SLOTS)?;
    let config = root_host_tools(config, runtime_workspace)?;
    for path in &manifest.schemas {
        let bytes = assets
            .get(path)
            .with_context(|| format!("pack has no schema asset {path:?}"))?;
        let sdl =
            std::str::from_utf8(bytes).with_context(|| format!("decoding pack schema {path:?}"))?;
        install_schema(&schema_access, sdl)
            .await
            .with_context(|| format!("installing pack schema {path:?}"))?;
    }
    // The Agent parent must exist under the evaluator before the pack is installed.
    let node_record: gents_documents::Node =
        serde_json::from_value(serde_json::json!({ "node_did": &node_did }))?;
    apply(
        &access,
        "eval.trial.create_node",
        &DesiredStateApplyPlan::new(vec![desired(
            Collection::Node,
            serde_json::to_value(&node_record)?,
        )])?,
    )
    .await
    .context("creating the evaluator-owned trial node")?;
    let node_doc = access
        .transact_readonly("eval.trial.node_owner", |txn| {
            let node_did = &node_did;
            Box::pin(async move {
                gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Node,
                    node_did,
                    node_did,
                )
                .await?
                .map(|(doc, _)| doc)
                .context("created trial node is unavailable")
            })
        })
        .await?;
    access
        .add_actor_relationship(
            "Node",
            &node_doc,
            "administrator",
            &::identity::Did::new(&spec.evaluator_did)?,
        )
        .await
        .context("granting the evaluator trial-node administration")?;
    // A reference is only installable once what it names exists.
    apply(
        &access,
        "eval.trial.install_inference",
        &inference_plan(&spec.inference, &node_did)?,
    )
    .await
    .context("installing the trial inference binding")?;
    if manifest.metadata.plugins.is_empty() {
        install_pack_documents(
            &access,
            &node_did,
            &identity,
            &config,
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .context(TRIAL_PACK_INSTALL)?;
    } else {
        install_pack_documents_with_plugins(
            &InstallTarget {
                access: &home.local_client_access(&spec.evaluator_did)?,
                owner: &node_did,
                plugin_home: Some(&StoreWriter::Offline(home.path().to_owned())),
            },
            &identity,
            &config,
            ShippedPlugins {
                manifest: &manifest,
                assets: assets.clone(),
                bindings: &slots,
                variables: crate::runner::freeze::pack::plugin_variables(&manifest),
                consent: SUBJECT_PLUGIN_CONSENT,
                held_user: Some(gents_pack::pack::plugin_wire::HeldUser::Held(
                    home.evaluator_identity(&spec.evaluator_did)?,
                )),
            },
            DocumentGraphPolicy {
                drift: DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
        )
        .await
        .map_err(PackChangeError::into_anyhow)
        .context(TRIAL_PACK_INSTALL)?;
    }
    let engineer = config.agents.iter().any(|agent| {
        agent.agent_did == agent_did
            && agent
                .tags
                .iter()
                .any(|tag| tag == gents_tools::builtin::self_config::ENGINEER_AGENT_TAG)
    });
    apply(
        &access,
        "eval.trial.select_agent",
        &DesiredStateApplyPlan::new(vec![desired(
            Collection::DefaultAgentSelection,
            serde_json::to_value(gents_documents::DefaultAgentSelection::new(
                &node_did, &agent_did,
            ))?,
        )])?,
    )
    .await?;
    if engineer {
        gents_documents::provision_default_admin_engineer(
            &access,
            &schema_access,
            &node_did,
            &agent_did,
        )
        .await
        .context("provisioning the selected trial Engineer")?;
    } else {
        access
            .transact_write("eval.trial.provision_selected_agent", |txn| {
                let node_did = &node_did;
                let agent_did = &agent_did;
                Box::pin(async move {
                    gents_documents::grant_selected_self_configuration(txn, node_did, agent_did)
                        .await
                })
            })
            .await
            .context("provisioning the selected trial Agent")?;
        gents_store::identity::GrantSet::for_recipient(
            gents_store::identity::Recipient::DefaultAgent,
        )
        .grant_direct(&schema_access, &::identity::Did::new(&agent_did)?)
        .await
        .context("granting the selected trial Agent policy delegation")?;
    }
    let root_readers = config
        .agents
        .iter()
        .filter(|agent| {
            agent.enabled
                && identity
                    .agent_bindings
                    .values()
                    .any(|binding| binding.agent_did == agent.agent_did)
        })
        .map(|agent| agent.agent_did.clone())
        .collect::<Vec<_>>();
    install_workspace_root(&access, &node_did, runtime_workspace, &root_readers).await?;
    install_core_packs(spec, home, &node_did, &agent_did, core_pack_archives).await?;
    let mut fixtures = spec.fixtures.clone();
    for fixture in &mut fixtures.documents {
        gents_pack::pack::bind_agent_references(&mut fixture.document, &identity.agent_bindings)?;
        fixture.document = bind_fixture_actors(&fixture.document, &node_did, &spec.evaluator_did);
        for reader in &mut fixture.session_readers {
            *reader = identity
                .agent_bindings
                .get(reader)
                .with_context(|| {
                    format!("fixture session reader references unknown agent slot {reader:?}")
                })?
                .agent_did
                .clone();
        }
    }
    let workspace = host_workspace;
    let mut owners = std::collections::BTreeSet::new();
    for fixture in &fixtures.documents {
        if fixture.session_agent_owned {
            let agent = fixture.document["agent_did"]
                .as_str()
                .context("agent-owned fixture session has no agent")?;
            if owners.insert(agent) {
                grant_trial_operations(home, agent).await?;
            }
        }
    }
    install_fixtures(
        &access,
        &fixtures,
        workspace,
        home,
        &identity.agent_bindings,
        evaluator,
        Some((&manifest, &assets)),
    )
    .await?;
    let mut agent_dids: BTreeSet<String> = identity
        .agent_bindings
        .values()
        .map(|binding| binding.agent_did.clone())
        .collect();
    agent_dids.insert(agent_did.clone());
    let mut trigger_ids: BTreeSet<String> = config
        .triggers
        .iter()
        .map(|trigger| trigger.trigger_id.clone())
        .collect();
    let mut session_ids = BTreeSet::new();
    let mut request_ids = BTreeSet::new();
    for fixture in &fixtures.documents {
        match fixture.collection.as_str() {
            "Agent" => {
                if let Some(id) = fixture.document["agent_did"].as_str() {
                    agent_dids.insert(id.to_owned());
                }
            }
            "Trigger" => {
                if let Some(id) = fixture.document["trigger_id"].as_str() {
                    trigger_ids.insert(id.to_owned());
                }
            }
            "AgentSession" => {
                if let Some(id) = fixture.document["session_id"].as_str() {
                    session_ids.insert(id.to_owned());
                }
            }
            "AgentRequest" => {
                if let Some(id) = fixture.document["request_id"].as_str() {
                    request_ids.insert(id.to_owned());
                }
            }
            _ => {}
        }
    }
    Ok(InstalledTrial {
        agent_did,
        agent_dids,
        trigger_ids,
        session_ids,
        request_ids,
    })
}

/// Leaves each of the subject's core packs on its agent as `gents init`
/// leaves them on the Engineer, through the same owner, from `archives`,
/// then turns on each of its enabled core packs as `gents config pack
/// starter --enable` does. The evaluator is the trial node's init User, so
/// it holds the store and signs the wire, as init's User does; the trial's
/// runtime has not started, so this is init's route through the home's own
/// store (Lean `Pack.CorePacks.enableRoute` with nothing serving the home).
/// A failure leaves the trial with no evidence, which grades as
/// infrastructure, and the next attempt starts from a fresh home.
async fn install_core_packs(
    spec: &TrialSpec,
    home: &EmbeddedHome,
    node_did: &str,
    agent_did: &str,
    archives: gents::core_packs::Archives<'_>,
) -> Result<()> {
    use gents::core_packs::{apply, resolve, Consent, CorePackTarget};
    use gents_pack::pack::core_packs::{enabled_wiring, init_wiring, StarterBundle};
    use gents_pack::pack::plugin_wire::{HeldUser, WireSigners};

    if spec.core_packs.is_empty() {
        return Ok(());
    }
    let access = home.local_client_access(&spec.evaluator_did)?;
    let identity = home.node_identity.clone();
    let runtime = move || -> Result<std::sync::Arc<dyn gents_store::identity::NodeIdentity>> {
        Ok(identity.clone())
    };
    let target = CorePackTarget {
        access: &access,
        owner: node_did,
        home: home.path(),
        engineer: agent_did,
        runtime: &runtime,
        signers: WireSigners {
            held_user: HeldUser::Held(home.evaluator_identity(&spec.evaluator_did)?),
            client: trial_wires_through_its_own_store,
        },
        registry: None,
        enable_with: "the eval definition's subject core_packs".to_owned(),
    };
    let bundle = StarterBundle::embedded();
    for coordinate in &spec.core_packs {
        let pack = bundle
            .by_coordinate(coordinate)
            .with_context(|| format!("{coordinate} is not a core pack"))?;
        let source = resolve(home.path(), pack.coordinate, archives, None).await?;
        apply(&target, &source, init_wiring(pack.profile), Consent::Init)
            .await
            .with_context(|| format!("installing core pack {coordinate} on the trial subject"))?;
    }
    for coordinate in &spec.enabled_core_packs {
        let pack = bundle
            .by_coordinate(coordinate)
            .with_context(|| format!("{coordinate} is not a core pack"))?;
        let source = resolve(home.path(), pack.coordinate, archives, None).await?;
        apply(
            &target,
            &source,
            enabled_wiring(pack.profile),
            Consent::Explicit,
        )
        .await
        .with_context(|| format!("enabling core pack {coordinate} on the trial subject"))?;
    }
    Ok(())
}

fn trial_wires_through_its_own_store(
    _: gents_store::config_client::GraphqlEndpoint,
    _: String,
    _: std::path::PathBuf,
    _: Vec<gents_pack::pack::plugin_wire::ClientWire>,
) -> futures::future::BoxFuture<'static, Result<Vec<Value>>> {
    Box::pin(async {
        anyhow::bail!("an eval trial wires its core packs through its own store, never a runtime")
    })
}

pub(crate) async fn grant_trial_operations(
    home: &gents_store::local::home::ServedHome,
    target: &str,
) -> Result<()> {
    use gents_store::config_client::NodePermission;

    let owner = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did())?);
    let target = ::identity::Did::new(target)?;
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::DocumentDelete,
        NodePermission::DacRelationAdd,
        NodePermission::DacRelationDelete,
    ] {
        owner.grant_node_permission(&target, permission).await?;
    }
    Ok(())
}

/// The evaluator is the trial node's init User and named this pack as the
/// subject, so the trial grants its plugins what they declare, as it grants
/// the subject's core packs (`install_core_packs`); the plugin runtime holds
/// each plugin to that declaration, and `refuse_plugin_host_reach` has
/// already refused a declaration the trial's isolation cannot hold.
const SUBJECT_PLUGIN_CONSENT: bool = true;

pub(super) fn frozen_slot_bindings(
    manifest: &PackManifest,
    binding: &InferenceBinding,
    named: &[String],
) -> Result<PackInferenceBindings> {
    let profile_id = binding
        .profile
        .get("profile_id")
        .and_then(Value::as_str)
        .context("the trial's InferenceProfile document has no profile_id")?;
    Ok(manifest
        .metadata
        .inference_slots
        .iter()
        .filter(|slot| !slot.optional || named.contains(&slot.name))
        .map(|slot| (slot.name.clone(), profile_id.to_owned()))
        .collect())
}

fn root_host_tools(mut config: PackConfig, workspace: &Path) -> Result<PackConfig> {
    let root = workspace
        .to_str()
        .with_context(|| format!("{} is not UTF-8", workspace.display()))?;
    for tools in &mut config.tools {
        if let Some(host) = tools.host.as_mut() {
            host.root.get_or_insert_with(|| root.to_owned());
        }
    }
    Ok(config)
}

pub(super) async fn apply(
    access: &ConfigAccess,
    operation: &'static str,
    plan: &DesiredStateApplyPlan,
) -> Result<()> {
    access
        .transact_write(operation, |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
}

pub(super) fn read_pack(pack_dir: &Path) -> Result<(PackManifest, BTreeMap<String, Vec<u8>>)> {
    let manifest_path = pack_dir.join("manifest.json");
    let manifest: PackManifest = serde_json::from_slice(
        &std::fs::read(&manifest_path)
            .with_context(|| format!("reading {}", manifest_path.display()))?,
    )
    .context("parsing pack manifest")?;
    let mut assets = BTreeMap::new();
    for path in declared_paths(&manifest) {
        let file = pack_dir.join(&path);
        let bytes = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
        assets.insert(path, bytes);
    }
    Ok((manifest, assets))
}

fn inference_plan(binding: &InferenceBinding, node_did: &str) -> Result<DesiredStateApplyPlan> {
    let mut backend = binding.backend.clone();
    own(&mut backend, "InferenceBackend", node_did)?;

    let mut sampling = match binding.sampling.clone() {
        Some(sampling) => sampling,
        None => serde_json::to_value(InferenceSampling {
            node_did: node_did.to_string(),
            sampling_id: format!("{node_did}:default-sampling"),
            ..Default::default()
        })?,
    };
    own(&mut sampling, "InferenceSampling", node_did)?;
    let wire = gents_inference::backends::registry::backend_fields(
        &serde_json::from_value(backend.clone())
            .context("the trial's InferenceBackend document is invalid")?,
    );
    if gents_inference::resolved::supports_sampling_seed(
        wire.backend_provider_kind,
        wire.openai_wire_api,
    ) {
        object(&mut sampling, "InferenceSampling")?.insert("seed".to_string(), json!(binding.seed));
    }
    let sampling_id = sampling
        .get("sampling_id")
        .and_then(Value::as_str)
        .context("the trial's InferenceSampling document has no sampling_id")?
        .to_string();

    let mut profile = binding.profile.clone();
    own(&mut profile, "InferenceProfile", node_did)?;
    object(&mut profile, "InferenceProfile")?.insert("sampling_id".to_string(), json!(sampling_id));

    let mut documents = Vec::new();
    for (collection, value) in [
        (Collection::InferenceRetryPolicy, &binding.retry_policy),
        (Collection::InferenceExecution, &binding.execution),
    ] {
        if let Some(value) = value {
            let mut value = value.clone();
            own(&mut value, collection.graphql_type(), node_did)?;
            documents.push(desired(collection, value));
        }
    }
    documents.extend([
        desired(Collection::InferenceBackend, backend),
        desired(Collection::InferenceSampling, sampling),
        desired(Collection::InferenceProfile, profile),
    ]);
    DesiredStateApplyPlan::new(documents)
}

pub(super) fn desired(collection: Collection, value: Value) -> DesiredStateApplyDocument {
    DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    }
}

pub(super) fn own(value: &mut Value, named: &str, node_did: &str) -> Result<()> {
    object(value, named)?.insert("node_did".to_string(), json!(node_did));
    Ok(())
}

pub(super) fn object<'a>(
    value: &'a mut Value,
    named: &str,
) -> Result<&'a mut serde_json::Map<String, Value>> {
    value
        .as_object_mut()
        .with_context(|| format!("the trial's {named} document is not an object"))
}

async fn install_workspace_root(
    access: &ConfigAccess,
    node_did: &str,
    workspace: &Path,
    reader_agents: &[String],
) -> Result<()> {
    let root = workspace
        .to_str()
        .with_context(|| format!("{} is not UTF-8", workspace.display()))?;
    gents_session::surface_root::root_publication::set_workspace_root_with_readers(
        access,
        node_did,
        root,
        None,
        true,
        reader_agents,
    )
    .await
    .context("publishing the trial workspace root")?;
    Ok(())
}

async fn install_fixtures(
    access: &ConfigAccess,
    fixtures: &TrialFixtures,
    workspace: &Path,
    home: &EmbeddedHome,
    bindings: &gents_pack::pack::PackAgentBindings,
    evaluator: &dyn gents_store::identity::NodeIdentity,
    pack: Option<(&PackManifest, &BTreeMap<String, Vec<u8>>)>,
) -> Result<()> {
    let trial_did = home.did();
    let schema_access = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(trial_did)?);
    for sdl in &fixtures.schemas {
        install_schema(&schema_access, sdl)
            .await
            .context("installing a fixture schema")?;
    }
    let mut configuration_docs = Vec::new();
    for fixture in &fixtures.documents {
        let document = bind_fixture_owner(&fixture.document, trial_did);
        if fixture.expired_client_request {
            anyhow::ensure!(
                fixture.collection == "AgentRequest"
                    && fixture.session_readers.is_empty()
                    && !fixture.session_agent_owned,
                "expired client request publication requires an AgentRequest fixture"
            );
            let agent_did = document["agent_did"]
                .as_str()
                .context("expired request fixture has no selected agent")?;
            let binding = bindings
                .values()
                .find(|binding| binding.agent_did == agent_did)
                .context("expired request fixture references an unknown agent binding")?;
            let agent = gents_store::identity::resolve_agent_identity(
                home.node_identity.as_ref(),
                binding,
            )?;
            expired_request::install(access, &document, home, evaluator, agent.as_ref()).await?;
            continue;
        }
        if fixture.collection == "AgentSession" {
            anyhow::ensure!(
                document["node_did"] == trial_did,
                "fixture session must belong to the trial node"
            );
        } else {
            anyhow::ensure!(
                fixture.session_readers.is_empty() && !fixture.session_agent_owned,
                "session ownership and readers require an AgentSession fixture"
            );
        }
        let agent_access = if fixture.session_agent_owned {
            let did = document["agent_did"]
                .as_str()
                .context("agent-owned fixture session has no agent")?;
            let binding = bindings
                .values()
                .find(|binding| binding.agent_did == did)
                .context("agent-owned fixture references an unknown agent binding")?;
            let identity = gents_store::identity::resolve_agent_identity(
                home.node_identity.as_ref(),
                binding,
            )?;
            Some(ConfigAccess::local_managed_agent(
                home.node.clone(),
                ::identity::Did::new(did)?,
                identity.as_ref(),
            )?)
        } else {
            None
        };
        let creator = agent_access.as_ref().unwrap_or(access);
        if fixture.collection == "AgentSession" {
            install_session_fixture(creator, &document, &fixture.session_readers).await?;
            continue;
        }
        if let Some(collection) = Collection::ALL.into_iter().find(|collection| {
            collection.graphql_type() == fixture.collection
                && matches!(
                    gents_protocol::schemas::identity_policy_resource(collection.graphql_type()),
                    Some("configuration" | "shared_inference_backends")
                )
        }) {
            configuration_docs.push(desired(collection, document));
            continue;
        }
        let schema = match pack {
            Some((manifest, assets)) => Some(trusted_fixture_schema(
                manifest,
                assets,
                fixtures,
                &fixture.collection,
                &[],
            )?),
            None => None,
        };
        create_document(
            creator,
            "eval.trial.fixture_document",
            &fixture.collection,
            &document,
            schema.as_deref(),
        )
        .await?;
    }
    if !configuration_docs.is_empty() {
        let plan = DesiredStateApplyPlan::new(configuration_docs)
            .context("planning configuration fixture documents")?;
        apply(access, "eval.trial.fixture_configuration", &plan)
            .await
            .context("applying configuration fixture documents")?;
    }
    for file in &fixtures.files {
        let path = workspace_path(workspace, &file.path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&path, &file.contents)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

async fn install_session_fixture(
    access: &ConfigAccess,
    document: &Value,
    readers: &[String],
) -> Result<()> {
    let session: gents_protocol::session::AgentSession = serde_json::from_value(document.clone())?;
    gents_protocol::session::validate_agent_session(&session)?;
    let actor = access
        .actor_did()
        .context("fixture session requires an authenticated creator")?;
    anyhow::ensure!(
        session
            .requester_did
            .as_deref()
            .unwrap_or(&session.agent_did)
            == actor,
        "fixture session creator does not match its requester or owned Agent"
    );
    let mut input = document.clone();
    let fields = object(&mut input, "AgentSession")?;
    fields.insert("relationships_pending".into(), json!(false));
    if fields
        .get("tags")
        .is_some_and(|value| value.as_array().is_some_and(Vec::is_empty))
    {
        fields.insert("tags".into(), Value::Null);
    }
    let target = ::identity::Did::new(&session.agent_did)?;
    let readers = readers
        .iter()
        .map(::identity::Did::new)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    access.transact_write("eval.trial.fixture_session", |txn| {
        let (session, input, target, readers) = (&session, &input, &target, &readers);
        Box::pin(async move {
            let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                txn, Collection::Agent, &session.node_did, &session.agent_did,
            ).await?.context("fixture session agent is unavailable")?;
            let mut input = input.clone();
            input["_agentID"] = agent_doc.clone().into();
            let response = txn.execute_client_signed_create(
                "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                &json!({"input": input}), gents_protocol::schemas::AGENT_SESSION,
            ).await?;
            let doc = gents_store::graphql::created_doc_id(&response, "AgentSession")?;
            gents_session::session::interrupt_marker::create_in_txn(txn, &doc, &session.node_did, &session.session_id).await?;
            gents_session::session::stage_session_relationships_in_txn(txn, &doc, &agent_doc, target).await?;
            for reader in readers {
                txn.add_actor_relationship("AgentSession", &doc, "reader", reader).await?;
            }
            Ok::<_, anyhow::Error>(())
        })
    }).await
}

/// The trial node is the runner's own, holding only the inference binding
/// and identities it installed, and the runner takes no drift decision: a
/// refusal over an existing document is settled in the pack, not by a flag.
const TRIAL_PACK_INSTALL: &str = "installing the trial pack; the eval runner takes no --overwrite or --keep, so a document the pack ships that the trial node already holds with other content (the runner installs the trial's inference binding itself) must be renamed in or dropped from the pack";

pub(super) async fn install_schema(access: &ConfigAccess, sdl: &str) -> Result<()> {
    let plan = gents_store::config_client::preview_schema_install(access, sdl).await?;
    gents_store::config_client::apply_schema_install(access, sdl, &plan.artifact_digest).await?;
    Ok(())
}

pub(crate) fn bind_fixture_owner(value: &Value, trial_did: &str) -> Value {
    bind_fixture_token(value, "$trial", trial_did)
}

pub(super) fn bind_fixture_actors(value: &Value, trial_did: &str, evaluator_did: &str) -> Value {
    bind_fixture_token(
        &bind_fixture_owner(value, trial_did),
        "$evaluator",
        evaluator_did,
    )
}

fn bind_fixture_token(value: &Value, token: &str, replacement: &str) -> Value {
    match value {
        Value::String(text) if text == token => Value::String(replacement.into()),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|v| bind_fixture_token(v, token, replacement))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), bind_fixture_token(value, token, replacement)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

pub(super) async fn create_document(
    access: &ConfigAccess,
    label: &'static str,
    collection: &str,
    document: &Value,
    schema: Option<&str>,
) -> Result<String> {
    let target = schema.map(|sdl| SeedSigningTarget::Sdl(sdl.to_owned()));
    create_document_with_signing(access, label, collection, document, target.as_ref()).await
}

pub(super) async fn create_document_with_signing(
    access: &ConfigAccess,
    label: &'static str,
    collection: &str,
    document: &Value,
    schema: Option<&SeedSigningTarget>,
) -> Result<String> {
    validate_collection_identifier(collection)?;
    let mutation = format!(
        "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
    );
    let variables = json!({ "input": document });
    access
        .transact_write(label, |txn| {
            let (mutation, variables) = (&mutation, &variables);
            Box::pin(async move {
                let response = match schema {
                    Some(SeedSigningTarget::Version(version)) => {
                        txn.execute_client_signed_create_for_version(mutation, variables, version)
                            .await?
                    }
                    Some(SeedSigningTarget::Sdl(sdl)) if txn.client_signed_configuration() => {
                        txn.execute_client_signed_create(mutation, variables, sdl)
                            .await?
                    }
                    None if txn.client_signed_configuration() => {
                        anyhow::bail!(
                            "client fixture creation requires its trusted authored schema"
                        )
                    }
                    _ => txn.execute_with_variables(mutation, variables).await?,
                };
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(&response, collection)?)
            })
        })
        .await
        .with_context(|| format!("creating a {collection} document"))
}

#[derive(Debug)]
pub(super) enum SeedSigningTarget {
    Sdl(String),
    Version(Box<gents_store::config_client::ValidatedSigningVersion>),
}

#[derive(Debug)]
pub(super) enum SeedSigningSchema {
    Target(SeedSigningTarget),
    Incompatible(String),
    Unauthored(String),
}

/// Lean `Eval.seedSchemaIncompatibleOutcome`: before any prompt stage has run,
/// the subject cannot have altered the schema, so an incompatibility is
/// harness/fixture `Infrastructure` (`not_evidence`); after a prompt stage, it
/// is `ModelAcceptance` (scored 0).
pub(super) fn seed_schema_incompatible_outcome(seen_prompt_stage: bool) -> crate::OutcomeKind {
    if seen_prompt_stage {
        crate::OutcomeKind::ModelAcceptance
    } else {
        crate::OutcomeKind::Infrastructure
    }
}

pub(super) async fn resolve_seed_signing_schema(
    spec: &TrialSpec,
    access: &ConfigAccess,
    collection: &str,
    document: &Value,
    seen_prompt_stage: bool,
) -> Result<SeedSigningSchema> {
    let Some(trusted) = trusted_seed_schema_opt(spec, collection)? else {
        return Ok(SeedSigningSchema::Unauthored(format!(
            "fixture collection {collection} has no trusted authored schema"
        )));
    };
    if gents_store::schema::catalog::is_runtime_collection(collection) {
        return Ok(SeedSigningSchema::Target(SeedSigningTarget::Sdl(trusted)));
    }
    let live_value = match access.collection_version(collection).await? {
        Some(live_value) => live_value,
        None if seen_prompt_stage => {
            return Ok(SeedSigningSchema::Incompatible(format!(
                "collection {collection} is missing on the trial node"
            )));
        }
        None => {
            return Ok(SeedSigningSchema::Target(SeedSigningTarget::Sdl(trusted)));
        }
    };
    let live: ::schema::CollectionVersion = serde_json::from_value(live_value)
        .with_context(|| format!("decoding live schema version for {collection}"))?;
    let ids = access.home_policy_ids().await?;
    match gents_store::config_client::ValidatedSigningVersion::validate_authored_evolution(
        &trusted, &live, document, ids,
    ) {
        Ok(validated) => Ok(SeedSigningSchema::Target(SeedSigningTarget::Version(
            Box::new(validated),
        ))),
        Err(reason) if reason.is_baseline_defect() => {
            anyhow::bail!("fixture baseline for collection {collection} is invalid: {reason}")
        }
        Err(reason) => Ok(SeedSigningSchema::Incompatible(format!(
            "live schema for collection {collection} breaks the fixture schema contract: {reason}"
        ))),
    }
}

pub(super) fn trusted_seed_schema_opt(
    spec: &TrialSpec,
    collection: &str,
) -> Result<Option<String>> {
    let (manifest, assets) = read_pack(&spec.pack_dir)?;
    let digest = digest_declared_assets(&manifest, |path| {
        assets
            .get(path)
            .map(Vec::as_slice)
            .with_context(|| format!("pack has no asset {path:?}"))
    })?;
    anyhow::ensure!(
        digest == spec.pack_digest,
        "pack digest changed before seeding the trial"
    );
    trusted_fixture_schema_opt(
        &manifest,
        &assets,
        &spec.fixtures,
        collection,
        &spec.fixtures.seed_schemas,
    )
}

pub(super) fn trusted_fixture_schema(
    manifest: &PackManifest,
    assets: &BTreeMap<String, Vec<u8>>,
    fixtures: &TrialFixtures,
    collection: &str,
    seed_schemas: &[String],
) -> Result<String> {
    trusted_fixture_schema_opt(manifest, assets, fixtures, collection, seed_schemas)?
        .with_context(|| format!("fixture collection {collection} has no trusted authored schema"))
}

fn trusted_fixture_schema_opt(
    manifest: &PackManifest,
    assets: &BTreeMap<String, Vec<u8>>,
    fixtures: &TrialFixtures,
    collection: &str,
    seed_schemas: &[String],
) -> Result<Option<String>> {
    let mut selected = None;
    let pack_schemas = manifest
        .schemas
        .iter()
        .map(|path| {
            let bytes = assets
                .get(path)
                .with_context(|| format!("pack has no schema asset {path:?}"))?;
            std::str::from_utf8(bytes).with_context(|| format!("decoding pack schema {path:?}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let known_collections: rapidhash::RapidHashMap<_, _> =
        query::parse_sdl(&gents_protocol::schemas::ALL.join("\n"))?
            .into_iter()
            .map(|schema| (schema.name.to_string(), schema.collection_id))
            .collect();
    for sdl in gents_protocol::schemas::ALL
        .iter()
        .copied()
        .chain(fixtures.schemas.iter().map(String::as_str))
        .chain(seed_schemas.iter().map(String::as_str))
        .chain(pack_schemas)
    {
        let schemas = query::parse_sdl_with_known_collections(sdl, known_collections.clone())?;
        if schemas.iter().any(|schema| schema.name == collection) {
            anyhow::ensure!(
                schemas.len() == 1,
                "fixture schema for {collection} must declare exactly one collection"
            );
            anyhow::ensure!(
                selected.is_none(),
                "fixture schema for {collection} is ambiguous"
            );
            selected = Some(sdl.to_owned());
        }
    }
    Ok(selected)
}

pub(super) fn workspace_path(workspace: &Path, relative: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        Path::new(relative)
            .components()
            .all(|component| matches!(component, Component::Normal(_))),
        "workspace path {relative:?} must stay inside the trial workspace"
    );
    Ok(workspace.join(relative))
}

#[cfg(test)]
mod tests;
