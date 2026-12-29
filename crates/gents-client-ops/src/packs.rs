use std::path::PathBuf;

use anyhow::{Context, Result};
use gents_pack::pack::core_packs::StarterBundle;
use gents_pack::pack::PackChangeError;
use gents_protocol::operations::pack::EditedDocuments;
use gents_store::config_client::ConfigAccess;
use serde_json::Value;

use crate::args::{
    JobPromoteArgs, JsonOutputFormat, PackAccountArgs, PackDriftArgs, PackInstallArgs,
    PackLoginArgs, PackRemoveArgs, PackUpdateArgs, PackWireArgs, PluginBindArgs, PluginUnbindArgs,
    ScopeArgs, TextJsonOutputFormat,
};
use crate::pack as command;

fn drift(edited: EditedDocuments) -> PackDriftArgs {
    PackDriftArgs {
        overwrite: edited == EditedDocuments::Overwrite,
        keep: edited == EditedDocuments::Keep,
    }
}

fn scope(home: PathBuf) -> ScopeArgs {
    ScopeArgs {
        home: Some(home),
        graphql: None,
        node_did: None,
    }
}

/// The packs installed in `home`, each with its registry status. A failed
/// registry lookup is that pack's `error`, never the whole read's: the
/// installed list is local, and offline, signed out or an unpublished pack
/// must not hide it. The CLI's `pack outdated` still fails on such a lookup,
/// for scripts.
pub async fn installed(home: PathBuf, registry: Option<String>) -> Result<Value> {
    let packs = command::update::outdated_packs(&scope(home), registry.as_deref()).await?;
    Ok(serde_json::json!({ "packs": packs }))
}

/// Lists a node's installations using the calling operator's authenticated access.
pub async fn installed_with_access(
    home: Option<PathBuf>,
    registry: Option<String>,
    access: ConfigAccess,
    node_did: String,
) -> Result<Value> {
    let packs = command::update::outdated_packs_on(
        home.as_deref(),
        Some((&access, &node_did)),
        registry.as_deref(),
    )
    .await?;
    Ok(serde_json::json!({ "packs": packs }))
}

pub async fn search(
    home: Option<PathBuf>,
    registry: Option<String>,
    query: String,
    page: u32,
) -> Result<Value> {
    command::registry::search_for_home_value(registry.as_deref(), home.as_deref(), &query, page)
        .await
}

pub async fn info(
    home: Option<PathBuf>,
    registry: Option<String>,
    package: String,
) -> Result<Value> {
    command::account::info_for_home_value(registry.as_deref(), home.as_deref(), &package).await
}

#[derive(Debug, Default)]
pub struct PackInstall {
    pub package: String,
    pub registry: Option<String>,
    pub inference_slots: Vec<String>,
    pub edited: EditedDocuments,
    pub grant_authority: bool,
    pub preview: bool,
    pub expect_digest: Option<String>,
    pub root_agents: Option<Vec<String>>,
}

/// Installs `package`, or with `preview` reports what the install would
/// write. With `expect_digest`, a pack whose content digest differs (the one
/// a preview reported, or a link named) is refused before any write. With
/// `root_agents`, the `PACK=AGENT` rows a preview listed, an approved install
/// grants its tool root to those agents only.
pub async fn install(home: PathBuf, change: PackInstall) -> Result<Value, PackChangeError> {
    let PackInstall {
        package,
        registry,
        inference_slots,
        edited,
        grant_authority,
        preview,
        expect_digest,
        root_agents,
    } = change;
    command::install_value(PackInstallArgs {
        package,
        inference_slots,
        dependency_variables: Vec::new(),
        bind_agents: Vec::new(),
        preview,
        scope: scope(home),
        output: JsonOutputFormat::Json,
        force_rebind_concrete_did: false,
        registry,
        drift: drift(edited),
        grant_authority,
        wire: Vec::new(),
        expect_digest,
        root_agents,
        move_pin_tools: Vec::new(),
        explicit: true,
    })
    .await
}

/// The Engineer's core packs as `home` has them: `installed`, installed and
/// not turned on (`not_enabled`), `missing` from the home and installable
/// from this release, or `unavailable` in this build. Read through whatever
/// serves the home, so it works while the runtime runs.
pub async fn core_packs(home: PathBuf) -> Result<Value> {
    core_packs_from(home, gents_core_packs::archives()).await
}

/// [`core_packs`], with `archives` as the release's `(coordinate, .pack
/// bytes)`.
pub async fn core_packs_from(home: PathBuf, archives: &[(&str, &[u8])]) -> Result<Value> {
    use crate::init::default_packs as owner;
    let packs = owner::status(&home, StarterBundle::embedded(), archives).await?;
    Ok(serde_json::json!({ "packs": packs }))
}

/// Turns on each of `packs` (core pack coordinates) for `home`'s Engineer,
/// installing one the home lacks from this release: the Engineer owns what
/// the pack ships, its plugins are wired and its skills attached as enabling
/// says. Returns `{enabled, failed}`. An installed pack is enabled through
/// the runtime serving the home when one does; a pack the home lacks needs
/// the home's own store, so it is refused while a runtime serves the home.
pub async fn enable_core_packs(home: PathBuf, packs: Vec<String>) -> Result<Value> {
    enable_core_packs_from(home, packs, gents_core_packs::archives()).await
}

/// [`enable_core_packs`], with `archives` as the release's.
pub async fn enable_core_packs_from(
    home: PathBuf,
    packs: Vec<String>,
    archives: &[(&str, &[u8])],
) -> Result<Value> {
    use crate::init::default_packs as owner;
    let packs = packs
        .iter()
        .map(|pack| owner::core_pack(StarterBundle::embedded(), &home, pack))
        .collect::<Result<Vec<_>>>()?;
    owner::enable(&home, archives, &packs, None).await
}

/// Installs each core pack `home` lacks from `archives`, as `init
/// --engineer` leaves it. Returns `{installed, not_installed}`.
pub async fn install_core_packs_from(home: PathBuf, archives: &[(&str, &[u8])]) -> Result<Value> {
    crate::init::default_packs::install_missing(&home, StarterBundle::embedded(), archives, None)
        .await
}

/// Wires the installed `plugin` into `agent`'s Tools and Context (or with
/// `remove`, takes it back out), or with `preview` reports what that would
/// write.
pub async fn wire(
    home: PathBuf,
    plugin: String,
    agent: String,
    targets_from: Vec<String>,
    remove: bool,
    preview: bool,
) -> Result<Value> {
    command::wire::wire_value(PackWireArgs {
        plugin,
        agent,
        targets_from,
        remove,
        preview,
        scope: scope(home),
    })
    .await
}

/// Promotes a finished dynamic run into the installed, wired tool
/// `gents/<name>`; the `PromoteReport` as JSON.
pub async fn promote(
    home: PathBuf,
    selector: String,
    name: Option<String>,
    agent: Option<String>,
) -> Result<Value> {
    crate::jobs::job_promote_value(JobPromoteArgs {
        scope: scope(home),
        selector,
        name,
        agent,
        registry: None,
        output: TextJsonOutputFormat::Json,
    })
    .await
}

/// Every dynamic script with a completed run, newest first: its completed
/// runs and the tools it was promoted to. Runs that failed, were cancelled or
/// timed out are not promotable (`promote::gate`) and are left out.
pub async fn dynamic_workflows(home: PathBuf) -> Result<Value> {
    use gents_observe::job_view::view::{list_jobs, JobFilter, StateFilter};
    use gents_protocol::job::{JobState, JobView};
    let (access, home) = crate::access::resolve_config_access(Some(&home), None).await?;
    let views = list_jobs(
        &access,
        &JobFilter {
            session_id: None,
            state: StateFilter::States(vec![JobState::Completed]),
            plugin: None,
        },
    )
    .await
    .map_err(crate::jobs::read_error)?;
    let promotions = gents_toolcalls::background::job::promote::list_promotions(&home)?;
    let mut scripts: std::collections::BTreeMap<&str, Vec<&JobView>> = Default::default();
    for view in views
        .iter()
        .filter(|view| gents_toolcalls::background::job::promote::gate(view).is_ok())
    {
        scripts.entry(&view.pin.script_id).or_default().push(view);
    }
    let mut workflows = Vec::new();
    for (script_id, runs) in scripts {
        let latest = runs
            .iter()
            .max_by_key(|view| view.created_at)
            .expect("a group has a run");
        let agent_did = gents_session::session::origin::load_session(
            &access,
            &latest.scope.node_did,
            &latest.session_id,
            latest.scope.requester_did.as_deref(),
        )
        .await?
        .map(|session| session.agent_did);
        workflows.push(serde_json::json!({
            "script_id": script_id,
            "handle": latest.handle,
            "runs": runs.len(),
            "last_run_at": latest.created_at,
            "agent_did": agent_did,
            "latest_address": latest.address,
            "promoted_as": promoted_as(&promotions, script_id),
        }));
    }
    workflows.sort_by_key(|workflow| std::cmp::Reverse(workflow["last_run_at"].as_u64()));
    // Installed workflows are the home's job plugins.
    let installed: Vec<Value> = gents_pack::plugin::store::list_records(&home)?
        .into_iter()
        .filter(|record| record.declaration.job.0)
        .map(|record| {
            serde_json::json!({
                "plugin": format!("{}/{}", record.namespace, record.name),
                "version": record.version,
                "description": record.declaration.description,
                "pack": record.owner_pack_coordinate,
            })
        })
        .collect();
    Ok(serde_json::json!({ "workflows": workflows, "installed": installed }))
}

/// One dynamic run, selected by its address (SESSION_ID:TOOL_CALL_ID) or tool
/// call id: its view, script and promotions.
pub async fn dynamic_workflow(home: PathBuf, selector: String) -> Result<Value> {
    let actor = gents_service::home_state::resolve_node_did(Some(&home), None)?;
    let (access, home) = crate::access::resolve_config_access(Some(&home), None).await?;
    let view = crate::jobs::resolve_job(&access, &actor, &selector, None).await?;
    let run = gents_toolcalls::background::job::promote::load_dynamic_run(
        &access,
        gents_observe::job_view::view::JobKey::RowDocId(view.row_doc_id),
    )
    .await?;
    let promotions = gents_toolcalls::background::job::promote::list_promotions(&home)?;
    Ok(serde_json::json!({
        "promoted_as": promoted_as(&promotions, &run.view.pin.script_id),
        "view": run.view,
        "script": run.script,
    }))
}

fn promoted_as(
    promotions: &[gents_toolcalls::background::job::promote::PromotionRecord],
    script_id: &str,
) -> Vec<String> {
    promotions
        .iter()
        .filter(|record| record.script_id == script_id)
        .map(|record| record.name.clone())
        .collect()
}

pub async fn plugin_slots(home: PathBuf) -> Result<Value> {
    let plugins = gents_pack::plugin::store::list_records(&home)?
        .into_iter()
        .filter_map(|record| {
            let slot = record.declaration.model_slot.clone()?;
            Some(serde_json::json!({
                "plugin": format!("{}/{}", record.namespace, record.name),
                "slot": slot,
                "profile": record.model_binding.map(|binding| binding.profile_id),
            }))
        })
        .collect::<Vec<_>>();
    if plugins.is_empty() {
        return Ok(serde_json::json!({"plugins": plugins, "profiles": []}));
    }
    let (access, owner) = command::resolve_scope_owner(&scope(home)).await?;
    let profiles = gents_pack::pack::inference_profile_options(&access, &owner).await?;
    Ok(serde_json::json!({"plugins": plugins, "profiles": profiles}))
}

/// What a person can wire: every installed plugin with its pack and whether
/// it declares jobs, and the installed packs that ship AgentTargets.
pub async fn wire_sources(home: PathBuf) -> Result<Value> {
    let plugins = gents_pack::plugin::store::list_records(&home)?
        .into_iter()
        .map(|record| {
            serde_json::json!({
                "plugin": format!("{}/{}", record.namespace, record.name),
                "pack": record.owner_pack_coordinate,
                "job": record.declaration.job.0,
            })
        })
        .collect::<Vec<_>>();
    let (access, owner) = command::resolve_scope_owner(&scope(home.clone())).await?;
    let mut target_packs = Vec::new();
    for pack in gents_pack::pack::installed_packs(Some(&home), Some((&access, &owner))).await? {
        let targets = gents_pack::pack::installed_pack_documents(&access, &owner, &pack.coordinate)
            .await?
            .into_iter()
            .filter(|(collection, _)| {
                *collection == gents_store::collection::Collection::AgentTarget
            })
            .map(|(_, id)| id)
            .collect::<Vec<_>>();
        if !targets.is_empty() {
            target_packs.push(serde_json::json!({"pack": pack.coordinate, "targets": targets}));
        }
    }
    Ok(serde_json::json!({"plugins": plugins, "target_packs": target_packs}))
}

pub async fn bind_plugin_slot(
    home: PathBuf,
    plugin: String,
    profile: Option<String>,
) -> Result<Value> {
    match profile {
        Some(profile) => {
            crate::plugin_bind::bind_value(PluginBindArgs {
                name: plugin,
                profile,
                scope: scope(home),
            })
            .await
        }
        None => crate::plugin_bind::unbind_value(PluginUnbindArgs {
            name: plugin,
            home: Some(home),
        }),
    }
}

pub async fn update(
    home: PathBuf,
    package: Option<String>,
    registry: Option<String>,
    edited: EditedDocuments,
) -> Result<Value, PackChangeError> {
    command::update::update_value(PackUpdateArgs {
        package,
        move_pin_tools: Vec::new(),
        inference_slots: Vec::new(),
        scope: scope(home),
        registry,
        drift: drift(edited),
        grant_authority: false,
    })
    .await
}

pub async fn remove(
    home: PathBuf,
    package: String,
    edited: EditedDocuments,
) -> Result<Value, PackChangeError> {
    command::remove_value(PackRemoveArgs {
        package,
        scope: scope(home),
        drift: drift(edited),
    })
    .await
}

pub async fn login(home: PathBuf, registry: Option<String>, token: String) -> Result<Value> {
    command::account::login_value(PackLoginArgs {
        username: None,
        password_stdin: false,
        token: Some(token),
        token_stdin: false,
        registry,
        home: Some(home),
    })
    .await
}

pub async fn logout(home: PathBuf, registry: Option<String>) -> Result<Value> {
    command::account::logout_value(PackAccountArgs {
        registry,
        home: Some(home),
    })
}

pub async fn whoami(home: PathBuf, registry: Option<String>) -> Result<Value> {
    command::account::whoami_value(PackAccountArgs {
        registry,
        home: Some(home),
    })
    .await
}

/// The body of `__plugin-build`, which the runtime starts under the command
/// sandbox: builds the pack's plugins, runs their cases when asked, and prints
/// one JSON object on stdout.
pub async fn plugin_build(dir: PathBuf, run_cases: bool) -> Result<()> {
    let build_dir = dir.clone();
    nuclei::task::spawn_blocking(move || -> Result<()> {
        let manifest = gents_pack::pack::authoring::read_manifest(&build_dir)?;
        for plugin in &manifest.metadata.plugins {
            command::build::build_plugin(&build_dir, &manifest, plugin)?;
        }
        Ok(())
    })
    .await
    .context("the plugin build task did not finish")?;
    let cases = if run_cases {
        Some(gents_plugin_exec::authoring_test::run_plugin_cases(&dir).await?)
    } else {
        None
    };
    crate::report::print_json(&serde_json::json!({ "cases": cases }))
}

/* ---- Pages: what the desktop's document door reads ---- */

/// The page documents of `node_did` that `access` may read, as listings.
pub async fn ux_pages(
    access: gents_store::config_client::ConfigAccess,
    node_did: String,
) -> Result<Vec<gents_documents::ux_page::UxListing>> {
    gents_documents::ux_page::list(&access, &node_did).await
}

/// The module a client loads for the page document listed as `id` on
/// `node_did`; a disabled page is refused.
pub async fn ux_page_module(
    access: gents_store::config_client::ConfigAccess,
    node_did: String,
    id: String,
) -> Result<gents_documents::ux_page::UxModule> {
    let page = gents_documents::ux_page::find(&access, &node_did, &id).await?;
    gents_documents::ux_page::load(&page)
}

pub fn local_home_node_did(home: &std::path::Path) -> Result<String> {
    let config = gents_service::home_state::read_init_config(home)?
        .ok_or_else(|| anyhow::anyhow!("the local node home is not initialized"))?;
    let node_did = config.node_did.trim();
    anyhow::ensure!(!node_did.is_empty(), "the local node home has no identity");
    Ok(node_did.to_owned())
}

/* ---- Pages: a page's data path ---- */

/// Runs one datastore tool the Page document listed as `request.ux` declares
/// on the agent `request.node_did`, through `access`.
pub async fn ux_data_call(
    access: ConfigAccess,
    request: gents_session::defra_tools::ux_data::UxDataCall,
) -> Result<Value> {
    gents_session::defra_tools::ux_data::call(&access, request).await
}

pub use gents_session::defra_tools::pack_data::{PackDataError, PackDataResult};

/// Execute one operation through the selected runtime's authenticated client
/// endpoint. The caller owns the signing key. A cancelled or unconfirmed
/// create must be reconciled before submitting another create.
pub async fn data_call(
    endpoint: gents_store::config_client::GraphqlEndpoint,
    request: gents_protocol::operations::pack::DataCall,
    cancel: &nuclei::sync::CancellationToken,
) -> Result<PackDataResult, PackDataError> {
    let node = endpoint
        .runtime_node_did()
        .ok_or_else(|| anyhow::anyhow!("select a runtime before calling pack data"))?
        .to_owned();
    endpoint
        .held_client_signing_capability()
        .map_err(anyhow::Error::from)?;
    let (grant, args) = gents_pack::pack::PackDataGrant::split(node, request);
    gents_session::defra_tools::pack_data::call(
        ConfigAccess::Graphql(endpoint),
        std::sync::Arc::new(grant),
        args,
        cancel,
    )
    .await
}

/// The surfaces and tools the Page document listed as `ux` may call on the
/// agent `node_did`, as the node has them.
pub async fn ux_data_surfaces(access: ConfigAccess, ux: String, node_did: String) -> Result<Value> {
    gents_session::defra_tools::ux_data::surfaces(&access, &ux, &node_did).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn signed_pack_data_calls_are_bound_to_the_installation() {
        use gents_documents::test_support::SignedHome;
        use gents_pack::pack::{DriftPolicy, PackIdentity};
        use gents_protocol::operations::pack::{DataCall, DataOperation};
        use serde_json::json;

        let home = SignedHome::start("pack-data", Default::default()).await;
        let node = home.node_did();
        let access = &home.user_access;
        home.store
            .node
            .add_collection("type PackNote { title: String }")
            .await
            .unwrap();
        let pack = PackIdentity {
            installation_doc_id: None,
            agent_bindings: Default::default(),
            coordinate: "acme/notes".into(),
            version: "1.0.0".into(),
            digest: gents_protocol::digest::sha256_digest(b"notes"),
            collections: Vec::new(),
            plugins: Vec::new(),
            dependencies: Vec::new(),
            explicit: true,
        };
        let mut config: gents_documents::PackConfig = serde_json::from_value(json!({
            "pages": [{
                "page_id": "notes", "node_did": node, "module": "export default {}",
                "tags": ["gents:pack:acme/notes"],
                "data": [{"surface": "notes", "tools": ["list_notes", "add_note"]}]
            }],
            "datastore_tool_surfaces": [{
                "surface_id": "notes", "node_did": node,
                "tags": ["gents:pack:acme/notes"],
                "entries": {"entries": [
                    {"kind": "query", "tool_name": "list_notes", "collection": "PackNote",
                     "description": "List notes", "fields": ["title"]},
                    {"tool_name": "add_note", "collection": "PackNote",
                     "description": "Add a note", "fields": [{"name": "title", "required": true}]},
                    {"tool_name": "private_note", "collection": "PackNote",
                     "description": "Add a private note", "fields": [{"name": "title", "required": true}]}
                ]}
            }]
        })).unwrap();
        gents_pack::pack::install_pack_documents(
            access,
            node,
            &pack,
            &config,
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let create = DataCall {
            coordinate: pack.coordinate.clone(),
            digest: pack.digest.clone(),
            page_id: "notes".into(),
            surface: "notes".into(),
            tool: "add_note".into(),
            operation: DataOperation::Create,
            args: serde_json::from_value(json!({"title": "First"})).unwrap(),
        };
        let cancel = nuclei::sync::CancellationToken::new();
        use gents_store::identity::NodeIdentity as _;
        let endpoint = |user: &gents_store::identity::KeyIdentity| {
            gents_store::config_client::runtime_endpoints::RuntimeEndpoints::new(
                user.client_signing_capability().unwrap(),
            )
            .endpoint(node, home.store.graphql_endpoint())
            .unwrap()
        };
        let caller = endpoint(&home.user);
        let call = |request| data_call(caller.clone(), request, &cancel);
        for refused in [
            DataCall {
                coordinate: "acme/other".into(),
                ..create.clone()
            },
            DataCall {
                digest: "stale".into(),
                ..create.clone()
            },
            DataCall {
                surface: "other".into(),
                ..create.clone()
            },
            DataCall {
                tool: "private_note".into(),
                ..create.clone()
            },
            DataCall {
                operation: DataOperation::Query,
                ..create.clone()
            },
        ] {
            assert!(matches!(
                call(refused).await,
                Err(PackDataError::Refused(_))
            ));
        }
        let cancelled = nuclei::sync::CancellationToken::new();
        cancelled.cancel();
        assert!(matches!(
            data_call(caller.clone(), create.clone(), &cancelled).await,
            Err(PackDataError::Cancelled)
        ));
        let result = call(create.clone()).await.unwrap();
        let PackDataResult::Created(output) = result else {
            panic!("expected a create")
        };
        assert_eq!(output["document"]["title"], "First");
        let doc = output["document_id"].as_str().unwrap();
        let query = DataCall {
            operation: DataOperation::Query,
            tool: "list_notes".into(),
            args: Default::default(),
            ..create.clone()
        };
        let result = call(query.clone()).await.unwrap();
        assert!(matches!(result, PackDataResult::Query(ref output) if output["count"] == 1));
        let mut recover = query.clone();
        recover.args.insert(
            "field_page".into(),
            json!({"doc_id": doc, "field": "title"}),
        );
        let recovered = call(recover).await.unwrap();
        assert!(
            matches!(recovered, PackDataResult::Query(ref output) if output["field_page"]["text"] == "First")
        );
        let stranger = gents_store::test_support::test_identity("pack-data-stranger");
        let stranger_access = endpoint(&stranger);
        let read = || data_call(stranger_access.clone(), query.clone(), &cancel);
        assert!(read().await.is_err());
        let did = identity::Did::new(stranger.did()).unwrap();
        for permission in [
            gents_store::config_client::NodePermission::CollectionGet,
            gents_store::config_client::NodePermission::DocumentRead,
        ] {
            access
                .grant_node_permission(&did, permission)
                .await
                .unwrap();
        }
        let docs = access
            .execute(
                "{ PackInstallation { _docID } Page { _docID } DatastoreToolSurface { _docID } }",
            )
            .await
            .unwrap();
        for name in ["PackInstallation", "Page", "DatastoreToolSurface"] {
            let id = docs["data"][name][0]["_docID"].as_str().unwrap();
            access
                .add_actor_relationship(name, id, "reader", &did)
                .await
                .unwrap();
        }
        assert!(
            matches!(read().await.unwrap(), PackDataResult::Query(ref output) if output["count"] == 1)
        );
        assert!(data_call(stranger_access.clone(), create.clone(), &cancel)
            .await
            .is_err());
        let page_id = docs["data"]["Page"][0]["_docID"].as_str().unwrap();
        access
            .delete_actor_relationship("Page", page_id, "reader", &did)
            .await
            .unwrap();
        assert!(read().await.is_err());
        let mut second = create.clone();
        second.args.insert("title".into(), json!("Second"));
        let (lost, fired) = gents_store::config_client::ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
            Some("tool.defra_write"), call(second),
        ).await;
        assert!(fired);
        assert!(matches!(lost, Err(PackDataError::Unconfirmed)));
        assert!(
            matches!(call(query.clone()).await.unwrap(), PackDataResult::Query(ref output) if output["count"] == 2)
        );
        config.datastore_tool_surfaces[0].enabled = false;
        let disabled = PackIdentity {
            version: "1.1.0".into(),
            digest: gents_protocol::digest::sha256_digest(b"notes-disabled"),
            ..pack.clone()
        };
        gents_pack::pack::install_pack_documents(
            access,
            node,
            &disabled,
            &config,
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        assert!(matches!(
            call(query.clone()).await,
            Err(PackDataError::Refused(_))
        ));
        assert!(call(DataCall {
            digest: disabled.digest.clone(),
            ..query.clone()
        })
        .await
        .is_err());
        gents_pack::pack::remove_pack(
            access,
            node,
            &pack.coordinate,
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        assert!(matches!(call(query).await, Err(PackDataError::Refused(_))));
        assert!(matches!(call(create).await, Err(PackDataError::Refused(_))));
    }

    #[test]
    fn local_home_node_did_reads_the_initialized_home_identity() {
        let home = tempfile::tempdir().unwrap();
        assert!(local_home_node_did(home.path()).is_err());
        gents_service::home_state::write_init_config(
            home.path(),
            &gents_service::state::StoredInitConfig {
                home: home.path().display().to_string(),
                node_name: "local".into(),
                node_did: "did:key:local".into(),
                key_path: None,
                identity_backend: None,
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: None,
                tool_ceiling: gents_service::args::ToolCeilingArg::Readonly,
                tool_root: None,
                store_encryption: None,
                document_acp: Default::default(),
                client_identity: None,
                registry: None,
            },
        )
        .unwrap();
        assert_eq!(local_home_node_did(home.path()).unwrap(), "did:key:local");
    }

    #[nuclei::test]
    async fn home_initialized_with_non_default_registry_resolves_packs_through_in_app_routes() {
        use clap::Parser as _;
        use std::sync::atomic::Ordering;

        let dir = crate::pack::test_support::assets_pack_dir("acme", "demo", "1.0.0");
        let (bytes, _) = gents_pack::pack::archive::pack_dir(dir.path()).unwrap();
        let digest = gents_protocol::digest::sha256_hex(&bytes);
        let (base_url, state) =
            crate::pack::registry::tests::serve_fake_pack("demo", "1.0.0", bytes, digest).await;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("node");
        let desktop = temp.path().join("desktop");
        let cli = crate::runtime_cli::RuntimeCli::try_parse_from([
            "gents",
            "init",
            "--home",
            home.to_str().unwrap(),
            "--desktop-home",
            desktop.to_str().unwrap(),
            "--node-name",
            "local",
            "--store-key-custody",
            "file",
            "--no-default-packs",
            "--registry",
            &format!("{base_url}/"),
        ])
        .unwrap();
        let crate::runtime_cli::RuntimeCommand::Init(init_args) = cli.command else {
            panic!("expected init command");
        };
        crate::init::init_home(*init_args, &crate::init::NoopInitHooks)
            .await
            .unwrap();
        assert_eq!(
            gents_store::local::home::recorded_registry(&home).as_deref(),
            Some(base_url.as_str())
        );

        let info_view = info(Some(home.clone()), None, "acme/demo".into())
            .await
            .unwrap();
        assert_eq!(info_view["latest"], "1.0.0");

        let install_report = install(
            home.clone(),
            PackInstall {
                package: "acme/demo".into(),
                registry: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(install_report["pack"], "demo");
        assert_eq!(state.downloads.load(Ordering::SeqCst), 1);

        let installed_view = installed(home.clone(), None).await.unwrap();
        let packs = installed_view["packs"].as_array().unwrap();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0]["pack"], "acme/demo");
        assert_eq!(packs[0]["latest"], "1.0.0");
        assert_eq!(packs[0]["outdated"], false);
        assert!(packs[0]["error"].is_null(), "{installed_view}");

        let signed_in = login(
            home.clone(),
            None,
            crate::pack::registry::tests::FAKE_TOKEN.into(),
        )
        .await
        .unwrap();
        assert_eq!(signed_in["registry"], base_url);
        let account = whoami(home.clone(), None).await.unwrap();
        assert_eq!(account["registry"], base_url);
        let signed_out = logout(home.clone(), None).await.unwrap();
        assert_eq!(signed_out["registry"], base_url);
        assert_eq!(signed_out["signed_out"], true);

        // Desktop re-provisioning without an explicit registry keeps the home's registry.
        crate::server_host::ensure_standard_home(
            &gents_store::test_support::test_edge(),
            crate::server_host::ProvisionOptions {
                home: home.clone(),
                desktop_root: desktop,
                node_name: "local".into(),
                tool_ceiling: gents_service::args::ToolCeilingArg::Readonly,
                tool_root: None,
                store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice::File,
                default_packs: false,
                registry: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            gents_store::local::home::recorded_registry(&home).as_deref(),
            Some(base_url.as_str())
        );
    }
}
