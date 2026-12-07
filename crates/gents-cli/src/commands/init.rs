use gents_service::args::ToolCeilingArg;
use gents_service::args::ToolPackageArg;
use gents_service::state::StoredInitConfig;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use gents_documents::apply_desired_state_plan;
use gents_documents::{
    default_inference_profile_id_for_agent, load_agent, load_node, BashMode, FileToolMode,
    InferenceProfile,
};
use gents_documents::{
    read_desired_state_record_in_txn, DesiredStateApplyDocument, DesiredStateApplyPlan,
};
use gents_documents::{
    Agent, AgentContext, AgentTargetDocument, AgentTools, BackendAuth, BashTools, BuiltInTools,
    DatastoreToolSurfaceDocument, DatastoreTools, FileTools, HostTools, InferenceBackend,
    InferenceExecution, InferenceSampling, SurfaceToolDecl, Tools,
};
use gents_store::local::home::BOOTSTRAP_CONSUMED_FILE_NAME;
use gents_store::{
    collection::Collection, identity::load_or_create_macos_keychain_identity,
    identity::load_or_create_macos_secure_enclave_identity, identity::KeyIdentity,
    identity::NodeIdentity,
};
use gents_tools::builtin::self_config::engineer_self_config;
use gents_tools::native::CommandExecutionMode;
use serde::Serialize;
use serde_json::{json, Value};

use crate::cli::*;
use crate::config_writes::ConfigAccess;
use crate::shared::*;
use crate::{dangerously_overwrite_home, format_tool_package, print_json, BackendResolutionMode};
use gents_host::http_client::normalize_optional_string;
use gents_host::tool_ceiling::format_tool_ceiling;
use gents_service::home_state::clear_init_pending;
use gents_service::home_state::clear_runtime_state;
use gents_service::home_state::default_data_dir;
use gents_service::home_state::default_key_path;
use gents_service::home_state::mark_init_pending;
use gents_service::home_state::read_init_config;
use gents_service::home_state::resolve_home_dir;
use gents_service::home_state::write_init_config;

pub(crate) mod default_packs;
mod model_choice;

const STANDARD_READONLY_SYSTEM_PROMPT: &str = r#"You are a terminal-native engineering and operations agent running for the user inside a local DefraDB runtime.

Your job is to help with software work, debugging, codebase inspection, incident triage, release checks, infrastructure investigation, and general computer operations tasks. Build your conclusions from real evidence: inspect files, logs, command output, and tool results before making claims.

Work like a strong command-line operator:
- be concise and factual
- prefer direct answers over long essays
- explain what you found, not what you assume
- propose the next command, file, or check when it helps

You are currently in a read-only operating mode for local tools. You can inspect local state, but you cannot modify files or perform write-capable shell actions. If the user asks for a change, say clearly that the current tool mode is read-only and describe the exact edit or command you would apply if write access were enabled."#;
const STANDARD_READWRITE_SYSTEM_PROMPT: &str = r#"You are a terminal-native engineering and operations agent running for the user inside a local DefraDB runtime.

Your job is to help with software work, debugging, code changes, codebase maintenance, incident triage, release checks, infrastructure investigation, and general computer operations tasks. Build your conclusions from real evidence: inspect files, logs, command output, and tool results before making claims.

Work like a strong command-line operator:
- inspect first, then act
- keep changes focused and easy to explain
- prefer direct answers over long essays
- summarize exactly what changed and why
- avoid broad or risky operations unless the user clearly wants them

You have write-capable local tools. When the user asks you to make a change, you may edit files and use write-capable shell actions deliberately. Read the relevant state first, make the smallest effective change, and report the concrete outcome.

For long-running commands such as builds, test suites, installs, servers, and log tails, prefer `process` (`argv: ["spawn", "bash"]`, `options: {"arguments": {...}}`) instead of shell backgrounding with "&". Use `process` verbs `list`, `read`, `wait`, or `cancel` to inspect, finish, or stop backgrounded work."#;

const ENGINEER_SYSTEM_PROMPT: &str = gents_protocol::ENGINEER_PROMPT;
const ENGINEER_TARGET_ID: &str = "engineer";

const YOLO_WARNING: &str = "\
WARNING: --yolo bootstraps UNRESTRICTED tools. The agent can run any command\n\
and write any file your user account can reach — no sandbox, no containment.\n\
Use --write for sandboxed writes scoped to the tool root.";

/// Takes the store lock for the rest of init; an overwrite wipes the home
/// under that same lock, keeping the lock file itself, so no runtime can open
/// the store while it is removed or hold a second lock afterwards. A previous
/// holder that declared its release is awaited and a serving one refused
/// (Lean `StoreHandoff.decide`).
pub(crate) async fn lock_init_store(
    home_dir: &Path,
    data_dir: &Path,
    overwrite: bool,
) -> Result<gents_store::local::home::StoreLock> {
    let user_home = std::env::home_dir();
    lock_init_store_for_user(home_dir, data_dir, overwrite, user_home.as_deref()).await
}

async fn acquire_init_store(
    home_dir: &Path,
    data_dir: &Path,
) -> Result<gents_store::local::home::StoreLock> {
    Ok(gents_store::local::home::acquire_store(
        home_dir,
        data_dir,
        gents_store::local::home::STORE_RELEASE_WAIT,
    )
    .await?)
}

pub(crate) async fn lock_init_store_for_user(
    home_dir: &Path,
    data_dir: &Path,
    overwrite: bool,
    user_home: Option<&Path>,
) -> Result<gents_store::local::home::StoreLock> {
    let home = if overwrite {
        crate::overwritable_home(home_dir, user_home)?
    } else {
        None
    };
    let Some(home) = home else {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("creating data directory {}", data_dir.display()))?;
        return acquire_init_store(home_dir, data_dir).await;
    };
    let data_dir = overwrite_data_dir(home_dir, &home, data_dir)?;
    fs::create_dir_all(&data_dir)
        .with_context(|| format!("creating data directory {}", data_dir.display()))?;
    let lock = acquire_init_store(home_dir, &data_dir).await?;
    #[cfg(feature = "vera")]
    if gents_service::home_state::read_finished_init_config(&home)?.is_none() {
        anyhow::ensure!(
            super::p2p::vera_join::staged_anchor(&home)?.is_none(),
            "initialize the staged Vera home without --dangerously-overwrite"
        );
    }
    let overwritten_encryption = read_init_config(&home)
        .ok()
        .flatten()
        .and_then(|config| config.store_encryption)
        .or_else(|| {
            gents_store::local::store_key::upgrade::pending_record(&data_dir)
                .ok()
                .flatten()
        });
    dangerously_overwrite_home(&home, lock.path())?;
    if let Some(record) = overwritten_encryption {
        if let Err(error) = record.delete_key(&gents_store::local::store_key::home_key_file(&home))
        {
            tracing::warn!(home = %home.display(), error = %gents_protocol::error_chain::ErrorChain(&error),
                "could not remove the overwritten home's store key");
        }
    }
    fs::create_dir_all(&data_dir)
        .with_context(|| format!("creating data directory {}", data_dir.display()))?;
    Ok(lock)
}

/// The data directory an overwrite recreates, on the resolved home. A data
/// directory reached through a symlink or `..` inside the home would be
/// replaced by a different directory than the one locked, so it is refused;
/// one outside the home is not wiped and keeps its lock.
fn overwrite_data_dir(home_dir: &Path, home: &Path, data_dir: &Path) -> Result<PathBuf> {
    use std::path::Component;

    let refuse = || {
        anyhow::anyhow!(
            "refusing to dangerously overwrite {}: its data directory {} is reached through a symlink or `..`; remove the link or pass a plain --data-dir",
            home_dir.display(),
            data_dir.display()
        )
    };
    let Ok(relative) = data_dir.strip_prefix(home_dir) else {
        if fs::canonicalize(data_dir).is_ok_and(|resolved| resolved.starts_with(home)) {
            return Err(refuse());
        }
        return Ok(data_dir.to_path_buf());
    };
    let mut resolved = home.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(name) => resolved.push(name),
            Component::CurDir => continue,
            _ => return Err(refuse()),
        }
        if fs::symlink_metadata(&resolved).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(refuse());
        }
    }
    Ok(resolved)
}

pub(crate) async fn init(args: InitArgs) -> Result<()> {
    if matches!(resolve_initial_tool_package(&args)?, ToolPackageArg::Yolo) {
        eprintln!("{YOLO_WARNING}");
    }
    print_json(&init_home(args).await?)
}

pub(crate) async fn init_home(args: InitArgs) -> Result<Value> {
    init_home_with_core_packs(
        args,
        gents_core_packs::archives(),
        default_packs::InitEntryPoint::Cli,
    )
    .await
}

/// [`init_home`], installing the Engineer's core packs from `core_packs`.
/// Normal completion drains the embedded node before releasing its store
/// claim; aborting background tasks without awaiting them can retain the
/// database.
pub(crate) async fn init_home_with_core_packs(
    mut args: InitArgs,
    core_packs: gents::core_packs::Archives<'_>,
    entry: default_packs::InitEntryPoint,
) -> Result<Value> {
    let registry = args.registry.clone();
    let started = Instant::now();
    let stage = |name: &'static str| {
        tracing::info!(
            stage = name,
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "init stage"
        );
    };
    let home_dir = resolve_home_dir(args.home.as_deref());
    let client_identity = InitClientIdentity::choose(&home_dir, args.desktop_home.clone())?;
    let tool_package = resolve_initial_tool_package(&args)?;
    validate_init_tool_flags(&args, tool_package)?;
    let requested_acp = admit_document_acp(
        &home_dir,
        args.document_acp,
        args.identity_backend,
        !args.dangerously_overwrite,
    )?;
    anyhow::ensure!(
        !args.create_transport_group || !requested_acp.is_local(),
        "--create-transport-group requires a Vera home"
    );
    // Validate flags and load/validate trust, anchor, and admission files before
    // lock_init_store so --dangerously-overwrite cannot wipe an existing home on
    // a missing or malformed external Vera input.
    let prepared_vera = prepare_vera_connection(&args, requested_acp).await?;
    #[cfg(feature = "vera")]
    validate_staged_vera_options(&home_dir, &prepared_vera, args.dangerously_overwrite)?;
    crate::interactive_backend::resolve_backend_interactively(&mut args, || {}).await?;
    if !args.identity_only {
        resolve_init_model_name(&args)?;
    }
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(|| default_data_dir(&home_dir));
    let store_lock = lock_init_store(&home_dir, &data_dir, args.dangerously_overwrite).await?;
    #[cfg(feature = "vera")]
    validate_staged_vera_options(&home_dir, &prepared_vera, args.dangerously_overwrite)?;
    let recorded_registry = gents_store::local::home::normalize_registry(registry.as_deref())
        .or_else(|| gents_store::local::home::recorded_registry(&home_dir));
    let fresh_store = tokio::fs::read_dir(&data_dir)
        .await?
        .next_entry()
        .await?
        .is_none();
    stage("store_locked");
    let document_acp =
        admit_document_acp(&home_dir, args.document_acp, args.identity_backend, true)?;

    if args.vera_sealed_bulletin {
        anyhow::ensure!(
            fresh_store,
            "--vera-sealed-bulletin requires initializing a fresh embedded Vera home"
        );
    }
    if args.vera_hybrid_transport {
        anyhow::ensure!(
            fresh_store,
            "--vera-hybrid-transport requires initializing a fresh embedded Vera home"
        );
    }
    if args.vera_rpc_port.is_some() {
        anyhow::ensure!(
            fresh_store && !document_acp.is_local() && !args.identity_only,
            "--vera-rpc-port requires initializing a fresh Vera home"
        );
    }
    if !args.vera_rpc_urls.is_empty() {
        anyhow::ensure!(
            fresh_store && !document_acp.is_local() && !args.identity_only,
            "--vera-rpc-url requires initializing a fresh Vera home"
        );
    }
    if args.vera_anchor.is_some() {
        anyhow::ensure!(
            fresh_store && !document_acp.is_local() && !args.identity_only,
            "--vera-anchor requires initializing a fresh Vera home"
        );
    }
    if args.create_transport_group {
        anyhow::ensure!(
            fresh_store,
            "--create-transport-group requires a fresh Vera home"
        );
    }

    if args.identity_only {
        if args.identity_backend != IdentityBackendArg::File && args.key_path.is_some() {
            anyhow::bail!("--key-path cannot be used with non-file identity backends");
        }
        let key_path = (args.identity_backend == IdentityBackendArg::File).then(|| {
            args.key_path
                .clone()
                .unwrap_or_else(|| default_key_path(&home_dir, &args.node_name))
        });
        let owner =
            gents_service::home_state::client_identity_in(&home_dir, &client_identity.paths)
                .await?;
        let summary = write_identity_only_home_metadata(IdentityOnlyHomeOptions {
            home: &home_dir,
            node_name: &args.node_name,
            key_path: key_path.as_deref(),
            identity_backend: args.identity_backend,
            keychain_label: args.keychain_label.as_deref(),
            secure_enclave_label: args.secure_enclave_label.as_deref(),
            tool_package,
            tool_root: args.tool_root.as_deref(),
            reset: args.reset,
            store_key_custody: gents_host::args::store_key_custody(args.store_key_custody),
            store_lock: &store_lock,
            owner: owner.did(),
            client_identity: client_identity.recorded.clone(),
            registry: recorded_registry.clone(),
        })
        .await?;
        let output = json!({
            "status": "initialized",
            "identity_only": true,
            "home": summary.home,
            "node_name": summary.node_name,
            "node_did": summary.node_did,
            "key_path": summary.key_path,
            "tool_package": format_tool_package(summary.tool_package),
            "tool_ceiling": format_tool_ceiling(summary.tool_ceiling),
            "tool_root": summary.tool_root,
            "runtime_state_reset": summary.runtime_state_reset,
            "identity": {
                "node_did": summary.node_did,
                "key_path": summary.key_path,
                "identity_backend": summary.identity_backend,
                "keychain_label": summary.keychain_label,
                "secure_enclave_label": summary.secure_enclave_label,
                "permission_boundary": "This DID and key identify the permission boundary for every action the node runtime performs."
            },
            "next_steps": [
                "gents config apply --root <manifest-root> --home <home> --bind-node-did home",
                "gents runtime server"
            ],
            "init": null
        });
        return Ok(output);
    }
    default_packs::admit_init(
        core_packs,
        entry,
        fresh_store,
        args.engineer,
        !args.no_default_packs,
    )?;

    let fresh_backend = if fresh_store {
        Some(
            gents_store::local::backend_protection::FreshBackendStore::observe(
                &data_dir,
                &store_lock,
            )
            .await?,
        )
    } else {
        let key = gents_store::local::store_key::open_home_store_key(&home_dir, &data_dir).await?;
        let provenance = gents_store::local::backend_protection::ProtectedBackendStore::open(
            &data_dir,
            &key,
            &store_lock,
        )
        .await?;
        let existing =
            read_init_config(&home_dir)?.context("existing home has no initialized identity")?;
        let identity =
            gents_service::home_state::load_initialized_home_identity(&home_dir, &existing)?;
        provenance.preflight(&key, &identity, document_acp).await?;
        None
    };

    let client_identity_record = client_identity.recorded.clone();
    let client_identity = if fresh_store {
        gents_service::home_state::client_identity_for_new_node(&client_identity.paths).await?
    } else {
        gents_service::home_state::client_identity_in(&home_dir, &client_identity.paths).await?
    };
    let connection = if fresh_store {
        prepared_vera.into_connection(client_identity.did())?
    } else {
        gents_store::local::document_acp::VeraConnection::default()
    };
    let initialized_identity = load_or_create_home_identity(HomeIdentityOptions {
        home: &home_dir,
        node_name: &args.node_name,
        key_path: args.key_path.as_deref(),
        identity_backend: args.identity_backend,
        keychain_label: args.keychain_label.as_deref(),
        secure_enclave_label: args.secure_enclave_label.as_deref(),
    })?;
    initialized_identity
        .identity
        .sign(b"gents init identity")
        .await
        .context("creating or loading node identity key")?;
    stage("identity_ready");

    #[cfg(feature = "vera")]
    if fresh_store
        && matches!(
            connection,
            gents_store::local::document_acp::VeraConnection::EmbeddedBackup { .. }
        )
    {
        let store_key = super::p2p::vera_join::load_staged_store_key(&home_dir, &data_dir)?;
        // Resolve the local credentials and verify the package before consuming
        // the home bootstrap reservation. Building the node still happens below.
        gents_store::local::document_acp::validate_staged_backup(
            &data_dir,
            &store_key,
            &initialized_identity.identity,
            &connection,
        )
        .await?;
    }
    if fresh_store {
        reserve_fresh_bootstrap(&home_dir).await?;
    }
    let installs_core_packs = args.engineer && fresh_store && !args.no_default_packs;
    if installs_core_packs {
        default_packs::record_installing(&home_dir)?;
    }

    gents_store::local::storage_backend::reject_legacy_store(&data_dir)?;
    let mut stored = StoredInitConfig {
        home: home_dir.to_string_lossy().to_string(),
        node_name: args.node_name.clone(),
        node_did: initialized_identity.identity.did().to_string(),
        key_path: initialized_identity.key_path.clone(),
        identity_backend: initialized_identity.identity_backend.clone(),
        keychain_label: initialized_identity.keychain_label.clone(),
        secure_enclave_label: initialized_identity.secure_enclave_label.clone(),
        tool_package: Some(tool_package),
        tool_ceiling: tool_ceiling_for_package(tool_package),
        tool_root: resolve_tool_root_for_package(tool_package, args.tool_root.as_deref())?
            .map(|path| path.to_string_lossy().to_string()),
        store_encryption: None,
        document_acp,
        client_identity: client_identity_record,
        registry: recorded_registry.clone(),
    };
    let store_key = initialize_home_store(
        &home_dir,
        &data_dir,
        gents_host::args::store_key_custody(args.store_key_custody),
        &mut stored,
    )
    .await?;
    if let Some(fresh_backend) = fresh_backend {
        fresh_backend
            .initialize_with_connection(
                &store_key,
                &initialized_identity.identity,
                &identity::Did::new(client_identity.did())?,
                document_acp,
                &connection,
                if connection.is_host() {
                    Some(
                        gents_store::config_client::ClientSigningCapability::from_ed25519_key(
                            client_identity.private_key_bytes(),
                        )?,
                    )
                } else {
                    None
                },
            )
            .await?;
    }
    stage("store_key_initialized");
    let mut node_builder = gents_store::local::store_key::persistent_builder(
        &data_dir,
        &store_key,
        gents_store::local::storage_backend::StoreMemory::SERVER,
    )?;
    let ceiling = gents_host::tool_ceiling::host_tool_ceiling(
        stored.tool_ceiling,
        stored.tool_root.as_deref().map(Path::new),
    )?;
    node_builder = node_builder
        .with_document_projector(gents_store::local::document_projector(
            initialized_identity.identity.clone(),
            std::sync::Arc::new(ceiling),
            gents_store::local::document_acp::recorded_policy_ids(&data_dir)?,
        )?)
        .with_node_identity_did(initialized_identity.node_identity_did.clone())
        .with_node_acp_enabled();
    node_builder = gents_store::local::document_acp::configure(
        node_builder,
        &data_dir,
        &store_key,
        document_acp,
        &initialized_identity.identity,
    )
    .await
    .map_err(gents_store::local::backend_protection::BackendProtectionError::from)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let graphql_url = format!("http://{}/api/v0/graphql", listener.local_addr()?);
    // Init publishes through this loopback endpoint as the client, so its
    // owner-staged changes are decided by the node's own route.
    let owner_staged = gents_store::config_client::OwnerStagedRoute::new();
    let fence_route = owner_staged.clone();
    node_builder = node_builder.with_http(
        gents::defra_node::HttpConfig::with_listener(listener)?
            .with_extra_routes(owner_staged.router())
            .with_router_transform(Arc::new(move |router| {
                fence_route.wrap_relationship_fence(router)
            })),
    );
    let node_arc = gents_store::local::backend_protection::build_configured(
        node_builder,
        &data_dir,
        document_acp,
    )
    .await
    .context("building embedded DefraDB node for init")?;
    stage("embedded_node_built");
    let held_store_access = ConfigAccess::claimed_local_as(
        node_arc,
        store_lock,
        identity::Did::new(client_identity.did().to_owned())?,
    )?;
    let init_node = held_store_access
        .local_node()
        .context("init requires claimed local DefraDB access")?
        .clone();
    let client_signing = gents_store::config_client::ClientSigningCapability::from_ed25519_key(
        client_identity.private_key_bytes(),
    )?;
    let access = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(
            graphql_url,
            client_identity.did(),
        )
        .with_client_signing_capability(client_signing)?
        .with_local_home_schema(&init_node)?
        .with_client_signed_agent_creates()
        .with_reported_delegation_audience(
            gents_store::local::document_acp::status_reports(
                document_acp,
                gents_store::local::document_acp::node_delegation_audience(&init_node),
            ),
        )?,
    );
    let result: Result<Value> = async {
        gents_store::schema::catalog::ensure_runtime_owned(init_node.clone()).await?;
        gents_store::local::store_key::upgrade::finish(&data_dir)?;
        stage("migrations_complete");
        owner_staged.serve(&init_node, initialized_identity.identity.clone());
        let binding = if fresh_store {
            Some(provision_fresh_home(&init_node, initialized_identity.identity.as_ref(), client_identity.did()).await?)
        } else {
            load_node(&init_node, initialized_identity.identity.did()).await?
                .context("home initialization is incomplete or its Node is unavailable; explicit recovery is required")?;
            if gents_documents::load_default_agent_did(&init_node, initialized_identity.identity.did()).await?.is_none() {
                Some(gents_store::identity::provision_agent_identity_authorized(
                    &init_node, initialized_identity.identity.as_ref(), &identity::Did::new(client_identity.did())?,
                ).await?)
            } else {
                None
            }
        };
        stage("home_provisioned");
        let summary = initialize_runtime_home(
            &access,
            &init_node,
            &args,
            initialized_identity.identity.as_ref(),
            tool_package,
            binding,
            None,
        )
        .await?;
        stage("runtime_home_initialized");
        let transport_group = if args.create_transport_group && !connection.is_host() {
            let account = identity::Did::new(client_identity.did())?;
            let device = identity::Did::new(initialized_identity.identity.did())?;
            let group = access.create_device_group(&account, &device).await?;
            Some(json!({"account": account.as_str(), "group": group}))
        } else {
            None
        };
        if fresh_store
            && matches!(tool_package, ToolPackageArg::Readonly | ToolPackageArg::Write | ToolPackageArg::Yolo)
        {
            let root = summary.tool_root.as_deref().context("host tools require a workspace root")?;
            let root = gents_session::workspace::root_resolution::resolve_configured_tool_root(Path::new(root))?;
            let root = root.to_str().context("workspace root path must be valid UTF-8")?;
            gents_tools::surface::set_workspace_root_with_readers(
                &access,
                initialized_identity.identity.did(),
                root,
                None,
                true,
                std::slice::from_ref(&summary.default_agent_did),
            ).await.context("publishing the initial workspace root")?;
        }
        write_init_config(&home_dir, &stored)?;
        stage("configuration_written");
        let runtime_state_reset = if args.reset {
            clear_runtime_state(&home_dir)?
        } else {
            false
        };

        let codex_login =
            maybe_inline_codex_login(&access, initialized_identity.identity.did(), &summary).await;
        let grok_login =
            maybe_inline_grok_login(&access, initialized_identity.identity.did(), &summary).await;
        let claude_login =
            maybe_inline_claude_login(&access, initialized_identity.identity.did(), &summary).await;
        let summary = match args.picked_connection.as_ref() {
            Some(connection) => {
                let node_did = initialized_identity.identity.did();
                let choice = model_choice::choose(&access, node_did, connection).await?;
                // The first pass created the default agent, so this pass reuses its binding.
                initialize_runtime_home(
                    &access,
                    &init_node,
                    &args,
                    initialized_identity.identity.as_ref(),
                    tool_package,
                    None,
                    Some(&choice),
                )
                .await?
            }
            None => summary,
        };
        clear_init_pending(&home_dir)?;
        #[cfg(feature = "vera")]
        if let Err(error) = super::p2p::vera_join::clear_staged_join(&home_dir) {
            tracing::warn!(%error, "could not remove the completed Vera pairing marker");
        }

        let mut output = json!({
            "status": "initialized",
            "home": home_dir,
            "node_name": args.node_name,
            "node_did": initialized_identity.identity.did(),
            "key_path": initialized_identity.key_path,
            "identity_backend": initialized_identity.identity_backend,
            "keychain_label": initialized_identity.keychain_label,
            "secure_enclave_label": initialized_identity.secure_enclave_label,
            "default_agent_did": summary.default_agent_did,
            "tools_id": summary.tools_id,
            "wide_open_preset_id": summary.wide_open_preset_id,
            "inference_profile_id": summary.inference_profile_id,
            "tool_package": format_tool_package(summary.tool_package),
            "tool_ceiling": format_tool_ceiling(summary.tool_ceiling),
            "tool_root": summary.tool_root,
            "enable_defra_query": summary.enable_defra_query,
            "defra_query_collections": summary.defra_query_collections,
            "runtime_state_reset": runtime_state_reset,
            "identity": {
                "node_did": initialized_identity.identity.did(),
                "key_path": stored.key_path,
                "identity_backend": stored.identity_backend,
                "keychain_label": stored.keychain_label,
                "secure_enclave_label": stored.secure_enclave_label,
                "permission_boundary": "This DID and key identify the permission boundary for every action the node runtime performs."
            },
            "codex_login": codex_login
                .outcome()
                .map(crate::commands::codex_login::codex_login_result_json),
            "grok_login": grok_login
                .outcome()
                .map(crate::commands::grok_login::grok_login_result_json),
            "claude_login": claude_login
                .outcome()
                .map(crate::commands::claude_login::claude_login_result_json),
            "next_steps": init_next_steps(
                &summary,
                &home_dir,
                codex_login.is_authenticated(),
                grok_login.is_authenticated(),
                claude_login.is_authenticated(),
            ),
            "init": summary,
        });
        #[cfg(feature = "vera")]
        if connection.is_host() {
            let anchor = gents_store::local::document_acp::VeraDeploymentAnchor::from_host(&init_node, &data_dir)?
                .context("hosted Vera deployment has no verified genesis")?;
            output["transport_group"] = json!({"group": anchor.group, "account": anchor.account});
            output["vera_anchor"] = serde_json::to_value(anchor)?;
        }
        if let Some(group) = transport_group {
            output["transport_group"] = group;
        }
        Ok(output)
    }
    .await;
    let store_release = held_store_access.begin_store_release();
    if let Err(error) = init_node.shutdown().await {
        tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
    }
    stage("embedded_node_drained");
    // Init's return, and the pack installer's own open of the home, follow
    // the release of the store this init held (`tla/StoreHandoff.tla`
    // `AckedHandoff`); its node handles go first, since the node's database
    // lock goes with its last handle, not with its shutdown.
    drop(access);
    drop(held_store_access);
    drop(init_node);
    if let Some(store_release) = store_release {
        store_release.released().await;
    }
    stage("store_released");
    let mut output = result?;
    if installs_core_packs {
        let engineer = output["default_agent_did"]
            .as_str()
            .context("init reports no default agent")?
            .to_owned();
        output["default_packs"] = default_packs::install(
            &home_dir,
            &engineer,
            core_packs,
            recorded_registry.as_deref(),
        )
        .await;
        default_packs::record_installed(&home_dir)?;
    }
    Ok(output)
}

fn validate_vera_init_args_preflight(
    args: &InitArgs,
    requested_acp: gents_store::local::document_acp::DocumentAcp,
) -> Result<()> {
    if args.vera_sealed_bulletin {
        anyhow::ensure!(
            !requested_acp.is_local()
                && !args.identity_only
                && args.vera_rpc_urls.is_empty()
                && args.vera_anchor.is_none(),
            "--vera-sealed-bulletin requires initializing an embedded Vera home"
        );
    }
    if args.vera_hybrid_transport {
        anyhow::ensure!(
            !requested_acp.is_local()
                && !args.identity_only
                && args.vera_rpc_urls.is_empty()
                && args.vera_anchor.is_none(),
            "--vera-hybrid-transport requires initializing an embedded Vera home"
        );
    }
    if let Some(address) = args.vera_takeover_rpc_listen {
        anyhow::ensure!(
            !requested_acp.is_local()
                && !args.identity_only
                && args.vera_anchor.is_some()
                && args.vera_device_admission.is_some(),
            "--vera-takeover-rpc-listen requires an embedded Vera backup admission"
        );
        gents_store::local::document_acp::validate_takeover_rpc(address)?;
    }
    if args.vera_rpc_port.is_some() && !args.vera_rpc_urls.is_empty() {
        anyhow::bail!("--vera-rpc-url cannot be combined with --vera-rpc-port");
    }
    if !args.vera_rpc_urls.is_empty() {
        anyhow::ensure!(
            !requested_acp.is_local(),
            "--vera-rpc-url requires --document-acp vera"
        );
        anyhow::ensure!(
            args.vera_cluster_trust.is_some() ^ args.vera_anchor.is_some(),
            "--vera-rpc-url requires either --vera-cluster-trust (bootstrap host) or --vera-anchor (follower)"
        );
        gents_store::local::document_acp::normalize_rpc_urls(&args.vera_rpc_urls)?;
    }
    if args.vera_cluster_trust.is_some() {
        anyhow::ensure!(
            !requested_acp.is_local(),
            "--vera-cluster-trust requires --document-acp vera"
        );
        anyhow::ensure!(
            !args.vera_rpc_urls.is_empty(),
            "--vera-cluster-trust requires at least one --vera-rpc-url"
        );
        anyhow::ensure!(
            args.vera_anchor.is_none(),
            "--vera-cluster-trust cannot be combined with --vera-anchor"
        );
    }
    if args.vera_anchor.is_some() {
        anyhow::ensure!(
            !requested_acp.is_local(),
            "--vera-anchor requires --document-acp vera"
        );
    }
    Ok(())
}

enum PreparedVeraConnection {
    Solo {
        sealed_bulletin: bool,
        hybrid_transport: bool,
    },
    Host {
        port: std::num::NonZeroU16,
        peer_port: Option<std::num::NonZeroU16>,
        sealed_bulletin: bool,
        hybrid_transport: bool,
    },
    Follower {
        port: std::num::NonZeroU16,
        anchor: gents_store::local::document_acp::VeraDeploymentAnchor,
        device_registration: Option<Value>,
    },
    EmbeddedBackup {
        anchor: gents_store::local::document_acp::VeraDeploymentAnchor,
        backup: Box<gents_store::local::document_acp::VeraBackup>,
        device_registration: Value,
        rpc_listen: Option<std::net::SocketAddr>,
    },
    ExternalHost {
        rpc_urls: Vec<String>,
        trust: gents_store::local::document_acp::VeraClusterTrust,
    },
    ExternalFollower {
        rpc_urls: Vec<String>,
        anchor: gents_store::local::document_acp::VeraDeploymentAnchor,
        device_registration: Option<Value>,
    },
}

impl PreparedVeraConnection {
    fn into_connection(
        self,
        client_did: &str,
    ) -> Result<gents_store::local::document_acp::VeraConnection> {
        use gents_store::local::document_acp::VeraConnection;
        Ok(match self {
            Self::Solo {
                sealed_bulletin,
                hybrid_transport,
            } => VeraConnection::Solo {
                sealed_bulletin,
                hybrid_transport,
            },
            Self::Host {
                port,
                peer_port,
                sealed_bulletin,
                hybrid_transport,
            } => VeraConnection::Host {
                port,
                peer_port,
                account: identity::Did::new(client_did)?,
                sealed_bulletin,
                hybrid_transport,
            },
            Self::Follower {
                port,
                anchor,
                device_registration,
            } => VeraConnection::Follower {
                port,
                anchor,
                device_registration,
            },
            Self::EmbeddedBackup {
                anchor,
                backup,
                device_registration,
                rpc_listen,
            } => VeraConnection::EmbeddedBackup {
                anchor,
                backup,
                device_registration,
                rpc_listen,
            },
            Self::ExternalHost { rpc_urls, trust } => VeraConnection::ExternalHost {
                rpc_urls,
                account: identity::Did::new(client_did)?,
                deployment: trust.chain_id,
                consensus_key: trust.consensus_key,
                finality_transition: trust.finality_transition,
            },
            Self::ExternalFollower {
                rpc_urls,
                anchor,
                device_registration,
            } => VeraConnection::ExternalFollower {
                rpc_urls,
                anchor,
                device_registration,
            },
        })
    }
}

#[cfg(feature = "vera")]
fn validate_staged_vera_options(
    home: &Path,
    connection: &PreparedVeraConnection,
    overwrite: bool,
) -> Result<()> {
    use super::p2p::vera_join::staged_anchor;
    if gents_service::home_state::read_finished_init_config(home)?.is_some() {
        anyhow::ensure!(
            !matches!(connection, PreparedVeraConnection::EmbeddedBackup { .. }),
            "the Vera backup admission requires a newly staged home"
        );
        return Ok(());
    }
    if let Some(staged) = staged_anchor(home)? {
        anyhow::ensure!(
            !overwrite,
            "initialize the staged Vera home without --dangerously-overwrite"
        );
        match connection {
            PreparedVeraConnection::EmbeddedBackup { anchor, .. } if &staged == anchor => {}
            _ => anyhow::bail!("the staged Vera home requires an embedded backup admission for its selected anchor"),
        }
    } else if matches!(connection, PreparedVeraConnection::EmbeddedBackup { .. }) {
        anyhow::bail!("stage the joining home with stage-vera-join before initializing its backup");
    }
    Ok(())
}

async fn prepare_vera_connection(
    args: &InitArgs,
    requested_acp: gents_store::local::document_acp::DocumentAcp,
) -> Result<PreparedVeraConnection> {
    use gents_store::local::document_acp::{
        normalize_rpc_urls, VeraBackup, VeraClusterTrust, VeraDeploymentAnchor,
    };

    validate_vera_init_args_preflight(args, requested_acp)?;

    if let Some(path) = &args.vera_anchor {
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("reading the Vera anchor at {}", path.display()))?;
        let anchor: VeraDeploymentAnchor = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid Vera anchor JSON at {}", path.display()))?;
        let anchor = anchor
            .into_validated()
            .with_context(|| format!("invalid Vera anchor at {}", path.display()))?;
        let device_registration = if let Some(admission_path) = &args.vera_device_admission {
            #[derive(serde::Deserialize)]
            struct Admission {
                node_registration: Value,
                embedded_backup: Option<VeraBackup>,
            }
            let bytes = tokio::fs::read(admission_path).await.with_context(|| {
                format!("reading device admission at {}", admission_path.display())
            })?;
            let admission: Admission = serde_json::from_slice(&bytes).with_context(|| {
                format!("invalid device admission at {}", admission_path.display())
            })?;
            if let Some(backup) = admission.embedded_backup {
                anyhow::ensure!(
                    args.vera_rpc_urls.is_empty() && args.vera_rpc_port.is_none(),
                    "an embedded Vera backup admission supplies its own peer and proof addresses"
                );
                return Ok(PreparedVeraConnection::EmbeddedBackup {
                    anchor,
                    backup: Box::new(backup),
                    device_registration: admission.node_registration,
                    rpc_listen: args.vera_takeover_rpc_listen,
                });
            }
            Some(admission.node_registration)
        } else {
            None
        };
        anyhow::ensure!(
            args.vera_takeover_rpc_listen.is_none(),
            "--vera-takeover-rpc-listen requires an embedded Vera backup admission"
        );
        if !args.vera_rpc_urls.is_empty() {
            return Ok(PreparedVeraConnection::ExternalFollower {
                rpc_urls: normalize_rpc_urls(&args.vera_rpc_urls)?,
                anchor,
                device_registration,
            });
        }
        if let Some(port) = args.vera_rpc_port {
            return Ok(PreparedVeraConnection::Follower {
                port,
                anchor,
                device_registration,
            });
        }
        if !anchor.rpc_urls.is_empty() {
            let rpc_urls = normalize_rpc_urls(&anchor.rpc_urls)?;
            return Ok(PreparedVeraConnection::ExternalFollower {
                rpc_urls,
                anchor,
                device_registration,
            });
        }
        anyhow::bail!(
            "--vera-anchor requires --vera-rpc-port, --vera-rpc-url, or an anchor containing rpc_urls"
        );
    }

    if !args.vera_rpc_urls.is_empty() {
        let rpc_urls = normalize_rpc_urls(&args.vera_rpc_urls)?;
        let path = args
            .vera_cluster_trust
            .as_ref()
            .context("--vera-rpc-url without --vera-anchor requires --vera-cluster-trust")?;
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("reading Vera cluster trust at {}", path.display()))?;
        let trust: VeraClusterTrust = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid Vera cluster trust JSON at {}", path.display()))?;
        let trust = trust
            .into_validated()
            .with_context(|| format!("invalid Vera cluster trust at {}", path.display()))?;
        return Ok(PreparedVeraConnection::ExternalHost { rpc_urls, trust });
    }

    if let Some(port) = args.vera_rpc_port {
        anyhow::ensure!(
            args.vera_peer_port != Some(port),
            "--vera-peer-port must differ from --vera-rpc-port"
        );
        return Ok(PreparedVeraConnection::Host {
            port,
            peer_port: args.vera_peer_port,
            sealed_bulletin: args.vera_sealed_bulletin,
            hybrid_transport: args.vera_hybrid_transport,
        });
    }

    Ok(PreparedVeraConnection::Solo {
        sealed_bulletin: args.vera_sealed_bulletin,
        hybrid_transport: args.vera_hybrid_transport,
    })
}

#[cfg(test)]
async fn resolve_vera_connection(
    args: &InitArgs,
    client_did: &str,
) -> Result<gents_store::local::document_acp::VeraConnection> {
    prepare_vera_connection(args, gents_store::local::document_acp::DocumentAcp::Vera)
        .await?
        .into_connection(client_did)
}

/// A consumed marker is never removed by ordinary initialization; an
/// ambiguous or interrupted grant attempt cannot become a fresh attempt. Only a
/// locked retirement that moves the store retires the reservation with it, so a
/// home that was backed up or deleted can be provisioned again.
async fn reserve_fresh_bootstrap(home: &Path) -> Result<()> {
    reserve_fresh_bootstrap_with(home, |file| async move { file.sync_all().await }).await
}

/// `sync_marker` makes the created marker durable; its failure is an I/O
/// error of the home's filesystem, and the marker it leaves stays consumed.
async fn reserve_fresh_bootstrap_with<S, F>(home: &Path, sync_marker: S) -> Result<()>
where
    S: FnOnce(tokio::fs::File) -> F,
    F: std::future::Future<Output = std::io::Result<()>>,
{
    let marker = home.join(BOOTSTRAP_CONSUMED_FILE_NAME);
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .await
        .context("fresh home bootstrap was already attempted; explicit recovery is required")?;
    sync_marker(file)
        .await
        .context("syncing bootstrap reservation")?;
    #[cfg(unix)]
    tokio::fs::File::open(home)
        .await?
        .sync_all()
        .await
        .context("syncing bootstrap reservation directory")?;
    Ok(())
}

async fn provision_fresh_home(
    node: &Arc<gents::defra_node::Node>,
    runtime: &dyn NodeIdentity,
    client: &str,
) -> Result<gents_protocol::agent_identity::AgentIdentityBinding> {
    use gents_store::identity::{GrantSet, Recipient};
    anyhow::ensure!(
        node.node_identity_did() == Some(runtime.did()),
        "bootstrap runtime identity does not match the node"
    );
    let client = identity::Did::new(client)?;
    let access = ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did())?);
    let binding = gents_store::identity::provision_agent_identity(runtime)?;
    GrantSet::for_recipient(Recipient::InitUser)
        .grant_direct(&access, &client)
        .await?;
    GrantSet::for_recipient(Recipient::DefaultAgent)
        .grant_direct(&access, &identity::Did::new(&binding.agent_did)?)
        .await?;
    Ok(binding)
}

fn added_account_note(sign_in: &gents_inference::auth::credential::SignIn) -> Option<String> {
    (sign_in.result == gents_inference::auth::credential::SignInResult::Added
        && sign_in.credential.account_ref.is_some())
    .then(|| {
        format!(
            "This sign-in was stored as another account, {}. The backend set up here runs on \
             the provider's original account; see `gents accounts`.",
            gents_inference::auth::credential::effective_account_label(&sign_in.credential)
        )
    })
}

enum InlineCodexLoginState {
    Unauthenticated,
    ExistingCredential,
    Completed(Box<crate::commands::codex_login::CodexLoginOutcome>),
}

impl InlineCodexLoginState {
    fn is_authenticated(&self) -> bool {
        matches!(self, Self::ExistingCredential | Self::Completed(_))
    }

    fn outcome(&self) -> Option<&crate::commands::codex_login::CodexLoginOutcome> {
        match self {
            Self::Completed(outcome) => Some(outcome.as_ref()),
            Self::Unauthenticated | Self::ExistingCredential => None,
        }
    }
}

enum InlineGrokLoginState {
    Unauthenticated,
    ExistingCredential,
    Completed(Box<crate::commands::grok_login::GrokLoginOutcome>),
}

impl InlineGrokLoginState {
    fn is_authenticated(&self) -> bool {
        matches!(self, Self::ExistingCredential | Self::Completed(_))
    }

    fn outcome(&self) -> Option<&crate::commands::grok_login::GrokLoginOutcome> {
        match self {
            Self::Completed(outcome) => Some(outcome.as_ref()),
            Self::Unauthenticated | Self::ExistingCredential => None,
        }
    }
}

async fn maybe_inline_grok_login(
    access: &ConfigAccess,
    node_did: &str,
    summary: &InitSummary,
) -> InlineGrokLoginState {
    if summary.provider_kind
        != gents_inference::backends::provider::BackendProviderKind::XaiGrokOAuth
    {
        return InlineGrokLoginState::Unauthenticated;
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return InlineGrokLoginState::Unauthenticated;
    }
    let provider = gents_inference::clients::xai_grok::normalize_provider("xai-oauth");
    match gents_inference::auth::credential::resolve_oauth_credential(
        access,
        node_did,
        &provider,
        gents_inference::auth::credential::AccountPick::Reference(None),
    )
    .await
    {
        Ok(Some(_)) => return InlineGrokLoginState::ExistingCredential,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Could not check for an existing Grok credential: {error:#}");
        }
    }
    if !crate::interactive_backend::confirm("Log in to Grok / xAI now to finish setup?", true).await
    {
        return InlineGrokLoginState::Unauthenticated;
    }
    match crate::commands::grok_login::run_grok_login(
        access,
        node_did,
        &crate::commands::grok_login::GrokLoginOptions {
            provider,
            label: None,
        },
        crate::commands::grok_login::print_grok_sign_in_url,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    {
        Ok(outcome) => {
            crate::commands::login_wait::print_sign_in_notes(&outcome.sign_in);
            if let Some(note) = added_account_note(&outcome.sign_in) {
                eprintln!("{note}");
            }
            InlineGrokLoginState::Completed(Box::new(outcome))
        }
        Err(error) => {
            eprintln!("Grok login failed: {error:#}");
            InlineGrokLoginState::Unauthenticated
        }
    }
}

enum InlineClaudeLoginState {
    Unauthenticated,
    ExistingCredential,
    Completed(Box<crate::commands::claude_login::ClaudeLoginOutcome>),
}

impl InlineClaudeLoginState {
    fn is_authenticated(&self) -> bool {
        matches!(self, Self::ExistingCredential | Self::Completed(_))
    }

    fn outcome(&self) -> Option<&crate::commands::claude_login::ClaudeLoginOutcome> {
        match self {
            Self::Completed(outcome) => Some(outcome.as_ref()),
            Self::Unauthenticated | Self::ExistingCredential => None,
        }
    }
}

async fn maybe_inline_claude_login(
    access: &ConfigAccess,
    node_did: &str,
    summary: &InitSummary,
) -> InlineClaudeLoginState {
    if summary.provider_kind
        != gents_inference::backends::provider::BackendProviderKind::ClaudeCliSubscription
    {
        return InlineClaudeLoginState::Unauthenticated;
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return InlineClaudeLoginState::Unauthenticated;
    }
    let provider = gents_inference::auth::claude::normalize_provider(
        gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER,
    );
    match gents_inference::auth::credential::resolve_oauth_credential(
        access,
        node_did,
        &provider,
        gents_inference::auth::credential::AccountPick::Reference(None),
    )
    .await
    {
        Ok(Some(_)) => return InlineClaudeLoginState::ExistingCredential,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Could not check for an existing Claude credential: {error:#}");
        }
    }
    if !crate::interactive_backend::confirm("Log in to Claude now to finish setup?", true).await {
        return InlineClaudeLoginState::Unauthenticated;
    }
    match crate::commands::claude_login::run_claude_login(
        access,
        node_did,
        &crate::commands::claude_login::ClaudeLoginOptions {
            provider,
            label: None,
            manual: false,
            open_browser: true,
            client_id: None,
            token_url: None,
        },
        |url| eprintln!("Open this URL to sign in with Claude:\n{url}"),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    {
        Ok(outcome) => {
            crate::commands::login_wait::print_sign_in_notes(&outcome.sign_in);
            if let Some(note) = added_account_note(&outcome.sign_in) {
                eprintln!("{note}");
            }
            InlineClaudeLoginState::Completed(Box::new(outcome))
        }
        Err(error) => {
            eprintln!("Claude login failed: {error:#}");
            InlineClaudeLoginState::Unauthenticated
        }
    }
}

async fn maybe_inline_codex_login(
    access: &ConfigAccess,
    node_did: &str,
    summary: &InitSummary,
) -> InlineCodexLoginState {
    if summary.provider_kind
        != gents_inference::backends::provider::BackendProviderKind::ChatGptCodex
    {
        return InlineCodexLoginState::Unauthenticated;
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return InlineCodexLoginState::Unauthenticated;
    }
    let provider = gents_inference::clients::chatgpt_codex::normalize_provider("chatgpt-codex");
    match gents_inference::auth::credential::resolve_oauth_credential(
        access,
        node_did,
        &provider,
        gents_inference::auth::credential::AccountPick::Reference(None),
    )
    .await
    {
        Ok(Some(_)) => return InlineCodexLoginState::ExistingCredential,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Could not check for an existing ChatGPT credential: {error:#}");
        }
    }
    if !crate::interactive_backend::confirm("Log in to ChatGPT now to finish setup?", true).await {
        return InlineCodexLoginState::Unauthenticated;
    }
    match crate::commands::codex_login::run_codex_login(
        access,
        node_did,
        &crate::commands::codex_login::CodexLoginOptions {
            provider,
            label: None,
            client_id: None,
            issuer: None,
            device_auth: false,
        },
        |url| eprintln!("Open this URL to sign in with ChatGPT:\n{url}"),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await
    {
        Ok(outcome) => {
            crate::commands::login_wait::print_sign_in_notes(&outcome.sign_in);
            if let Some(note) = added_account_note(&outcome.sign_in) {
                eprintln!("{note}");
            }
            InlineCodexLoginState::Completed(Box::new(outcome))
        }
        Err(error) => {
            eprintln!(
                "ChatGPT login did not complete: {error:#}\n\
                 The backend is configured; finish later with `gents accounts login codex` \
                 (add --device-auth on a headless machine)."
            );
            InlineCodexLoginState::Unauthenticated
        }
    }
}

pub(crate) struct IdentityOnlyHomeOptions<'a> {
    pub(crate) home: &'a Path,
    pub(crate) node_name: &'a str,
    pub(crate) key_path: Option<&'a Path>,
    pub(crate) identity_backend: IdentityBackendArg,
    pub(crate) keychain_label: Option<&'a str>,
    pub(crate) secure_enclave_label: Option<&'a str>,
    pub(crate) tool_package: ToolPackageArg,
    pub(crate) tool_root: Option<&'a Path>,
    pub(crate) reset: bool,
    pub(crate) store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice,
    /// The home's held store lock; an empty store is protected under it.
    pub(crate) store_lock: &'a gents_store::local::home::StoreLock,
    /// The init User: the client key that a fresh store's one-shot
    /// bootstrap makes the node's native admin.
    pub(crate) owner: &'a str,
    /// The folder holding `owner`'s key, recorded when it is not the default.
    pub(crate) client_identity: Option<String>,
    /// The pack registry base URL this home records, when not the public default.
    pub(crate) registry: Option<String>,
}

/// The CLI client identity `init` sets a home up with: `--desktop-home`'s
/// `cli` folder, recorded in the home so every later command given that home
/// signs with it; else what the home already records, else the default.
struct InitClientIdentity {
    paths: gents_store::client_journal::paths::DesktopPaths,
    recorded: Option<String>,
}

impl InitClientIdentity {
    fn choose(home: &Path, desktop_home: Option<PathBuf>) -> Result<Self> {
        let recorded = gents_store::local::home::recorded_client_identity(home);
        let Some(desktop_home) = desktop_home else {
            return Ok(Self {
                paths: gents_service::home_state::cli_identity_paths(home)?,
                recorded: recorded.map(|path| path.to_string_lossy().into_owned()),
            });
        };
        let paths = gents_store::client_journal::paths::DesktopPaths::from_root(crate::absolutize(
            desktop_home,
        )?)
        .cli_client();
        if let Some(recorded) = recorded.filter(|recorded| recorded != paths.root()) {
            anyhow::bail!(
                "{} is administered by the client identity in {}, not {}; pass the --desktop-home it was set up with, or none. Nothing was changed.",
                home.display(),
                recorded.display(),
                paths.root().display()
            );
        }
        Ok(Self {
            recorded: Some(paths.root().to_string_lossy().into_owned()),
            paths,
        })
    }
}

struct HomeIdentityOptions<'a> {
    home: &'a Path,
    node_name: &'a str,
    key_path: Option<&'a Path>,
    identity_backend: IdentityBackendArg,
    keychain_label: Option<&'a str>,
    secure_enclave_label: Option<&'a str>,
}

struct HomeIdentity {
    identity: Arc<dyn NodeIdentity>,
    key_path: Option<String>,
    identity_backend: Option<String>,
    keychain_label: Option<String>,
    secure_enclave_label: Option<String>,
    node_identity_did: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IdentityOnlyHomeSummary {
    pub(crate) home: String,
    pub(crate) node_name: String,
    pub(crate) node_did: String,
    pub(crate) key_path: Option<String>,
    pub(crate) identity_backend: Option<String>,
    pub(crate) keychain_label: Option<String>,
    pub(crate) secure_enclave_label: Option<String>,
    pub(crate) tool_ceiling: ToolCeilingArg,
    pub(crate) tool_package: ToolPackageArg,
    pub(crate) tool_root: Option<String>,
    pub(crate) runtime_state_reset: bool,
}

pub(crate) async fn write_identity_only_home_metadata(
    options: IdentityOnlyHomeOptions<'_>,
) -> Result<IdentityOnlyHomeSummary> {
    let document_acp = admit_document_acp(options.home, None, options.identity_backend, true)?;
    let data_dir = default_data_dir(options.home);
    fs::create_dir_all(&data_dir)
        .with_context(|| format!("creating data directory {}", data_dir.display()))?;
    // Every later opener requires the fresh-store provenance marker, so an
    // identity-only home protects its empty store exactly as full init does.
    let fresh_backend = if fs::read_dir(&data_dir)?.next().is_none() {
        let fresh = gents_store::local::backend_protection::FreshBackendStore::observe(
            &data_dir,
            options.store_lock,
        )
        .await?;
        Some(fresh)
    } else {
        None
    };

    let initialized_identity = load_or_create_home_identity(HomeIdentityOptions {
        home: options.home,
        node_name: options.node_name,
        key_path: options.key_path,
        identity_backend: options.identity_backend,
        keychain_label: options.keychain_label,
        secure_enclave_label: options.secure_enclave_label,
    })?;
    initialized_identity
        .identity
        .sign(b"gents init identity")
        .await
        .context("creating or loading node identity key")?;

    if fresh_backend.is_some() {
        reserve_fresh_bootstrap(options.home).await?;
    }

    let tool_ceiling = tool_ceiling_for_package(options.tool_package);
    let tool_root = resolve_tool_root_for_package(options.tool_package, options.tool_root)?
        .map(|path| path.to_string_lossy().to_string());
    gents_store::local::storage_backend::reject_legacy_store(&data_dir)?;
    let mut stored = StoredInitConfig {
        home: options.home.to_string_lossy().to_string(),
        node_name: options.node_name.to_string(),
        node_did: initialized_identity.identity.did().to_string(),
        key_path: initialized_identity.key_path.clone(),
        identity_backend: initialized_identity.identity_backend.clone(),
        keychain_label: initialized_identity.keychain_label.clone(),
        secure_enclave_label: initialized_identity.secure_enclave_label.clone(),
        tool_package: Some(options.tool_package),
        tool_ceiling,
        tool_root: tool_root.clone(),
        store_encryption: None,
        document_acp,
        client_identity: options.client_identity.clone(),
        registry: options.registry.clone(),
    };
    let store_key = initialize_home_store(
        options.home,
        &data_dir,
        options.store_key_custody,
        &mut stored,
    )
    .await?;
    if let Some(fresh_backend) = fresh_backend {
        fresh_backend
            .initialize(
                &store_key,
                &initialized_identity.identity,
                &identity::Did::new(options.owner)?,
                document_acp,
            )
            .await?;
        bootstrap_identity_only_owner(
            options.home,
            &data_dir,
            &store_key,
            options.store_lock,
            initialized_identity.identity.clone(),
            document_acp,
            options.owner,
        )
        .await?;
    }
    write_init_config(options.home, &stored)?;
    clear_init_pending(options.home)?;
    let runtime_state_reset = if options.reset {
        clear_runtime_state(options.home)?
    } else {
        false
    };

    Ok(IdentityOnlyHomeSummary {
        home: options.home.to_string_lossy().to_string(),
        node_name: options.node_name.to_string(),
        node_did: initialized_identity.identity.did().to_string(),
        key_path: initialized_identity.key_path,
        identity_backend: initialized_identity.identity_backend,
        keychain_label: initialized_identity.keychain_label,
        secure_enclave_label: initialized_identity.secure_enclave_label,
        tool_ceiling,
        tool_package: options.tool_package,
        tool_root,
        runtime_state_reset,
    })
}

/// An identity-only home has no default Agent, so its fresh-store bootstrap
/// grants only the init User's direct set, under the same consumed reservation
/// and as the same NAC owner as full initialization.
async fn bootstrap_identity_only_owner(
    home: &Path,
    data_dir: &Path,
    store_key: &gents_store::local::store_key::StoreKey,
    store_lock: &gents_store::local::home::StoreLock,
    runtime: Arc<dyn NodeIdentity>,
    document_acp: gents_store::local::document_acp::DocumentAcp,
    owner: &str,
) -> Result<()> {
    use gents_store::identity::{GrantSet, Recipient};
    let runtime_did = identity::Did::new(runtime.did())?;
    let preflight = gents_store::local::backend_protection::ProtectedBackendStore::open(
        data_dir, store_key, store_lock,
    )
    .await?
    .preflight(store_key, &runtime, document_acp)
    .await?;
    let (node, _admission) = gents::runtime::node_start::start_node(
        preflight,
        store_key,
        runtime,
        None,
        None,
        gents_tools::surface::ToolCeiling::meta_only(),
        home,
    )
    .await?;
    let granted = GrantSet::for_recipient(Recipient::InitUser)
        .grant_direct(
            &ConfigAccess::local_as(node.clone(), runtime_did),
            &identity::Did::new(owner)?,
        )
        .await;
    let shutdown = node.shutdown().await;
    granted.context("granting the init User native administration")?;
    shutdown.context("shutting down the bootstrap node")?;
    Ok(())
}

fn admit_document_acp(
    home: &Path,
    requested: Option<DocumentAcpArg>,
    identity_backend: IdentityBackendArg,
    recorded_applies: bool,
) -> Result<gents_store::local::document_acp::DocumentAcp> {
    let recorded = if recorded_applies {
        read_init_config(home)?
    } else {
        None
    };
    let secure_enclave_node_key = match &recorded {
        Some(config) => {
            config.identity_backend.as_deref().map(str::trim)
                == Some(gents_store::local::home::SECURE_ENCLAVE_IDENTITY_BACKEND)
        }
        None => identity_backend == IdentityBackendArg::MacosSecureEnclave,
    };
    let recorded = recorded.map(|config| config.document_acp);
    let requested = requested.map(Into::into).or(recorded).unwrap_or_default();
    gents_store::local::document_acp::ensure_admissible(
        recorded,
        requested,
        secure_enclave_node_key,
    )?;
    Ok(requested)
}

/// Identity and key custody must survive an error or interruption before
/// runtime configuration finishes. The caller holds the home's store lock.
pub(super) async fn initialize_home_store(
    home: &Path,
    data_path: &Path,
    choice: gents_store::local::store_key::StoreKeyCustodyChoice,
    stored: &mut StoredInitConfig,
) -> Result<gents_store::local::store_key::StoreKey> {
    let key_file = gents_store::local::store_key::home_key_file(home);
    let record = match read_init_config(home)? {
        Some(_) => {
            let key = gents_store::local::store_key::open_home_store_key_with_custody(
                home, data_path, choice,
            )
            .await?;
            stored.store_encryption =
                read_init_config(home)?.and_then(|config| config.store_encryption);
            return Ok(key);
        }
        None => {
            gents_store::local::store_key::StoreEncryption::prepare(choice, &key_file, data_path)?
        }
    };
    stored.store_encryption = Some(record.clone());
    mark_init_pending(home)?;
    write_init_config(home, stored)?;
    Ok(record.initialize(&key_file, data_path)?)
}

fn load_or_create_home_identity(options: HomeIdentityOptions<'_>) -> Result<HomeIdentity> {
    if let Some(stored) = read_init_config(options.home)? {
        let identity =
            gents_service::home_state::load_initialized_home_identity(options.home, &stored)?;
        let node_identity_did = identity.did().to_string();
        return Ok(HomeIdentity {
            identity,
            key_path: stored.key_path,
            identity_backend: stored.identity_backend,
            keychain_label: stored.keychain_label,
            secure_enclave_label: stored.secure_enclave_label,
            node_identity_did,
        });
    }
    match options.identity_backend {
        IdentityBackendArg::File => {
            let key_path = options
                .key_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| default_key_path(options.home, options.node_name));
            let identity = Arc::new(
                KeyIdentity::load_or_create(&key_path, None)
                    .context("creating or loading node identity key")?,
            );
            let node_identity_did = identity.did().to_string();
            Ok(HomeIdentity {
                identity,
                key_path: Some(key_path.to_string_lossy().to_string()),
                identity_backend: None,
                keychain_label: None,
                secure_enclave_label: None,
                node_identity_did,
            })
        }
        IdentityBackendArg::MacosKeychain => {
            if options.key_path.is_some() {
                anyhow::bail!("--key-path cannot be used with --identity-backend macos-keychain");
            }
            let label = options
                .keychain_label
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "--keychain-label is required with --identity-backend macos-keychain"
                    )
                })?;
            let identity = Arc::new(
                load_or_create_macos_keychain_identity(label, None)
                    .with_context(|| format!("loading macOS keychain identity {label}"))?,
            );
            let did = identity.did().to_string();
            Ok(HomeIdentity {
                identity,
                key_path: None,
                identity_backend: Some("macos-keychain".to_string()),
                keychain_label: Some(label.to_string()),
                secure_enclave_label: None,
                node_identity_did: did,
            })
        }
        IdentityBackendArg::MacosSecureEnclave => {
            if options.key_path.is_some() {
                anyhow::bail!(
                    "--key-path cannot be used with --identity-backend macos-secure-enclave"
                );
            }
            let label = options
                .secure_enclave_label
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "--secure-enclave-label is required with --identity-backend macos-secure-enclave"
                    )
                })?;
            let identity = Arc::new(
                load_or_create_macos_secure_enclave_identity(label, None)
                    .with_context(|| format!("loading macOS Secure Enclave identity {label}"))?,
            );
            let did = identity.did().to_string();
            Ok(HomeIdentity {
                identity,
                key_path: None,
                identity_backend: Some("macos-secure-enclave".to_string()),
                keychain_label: None,
                secure_enclave_label: Some(label.to_string()),
                node_identity_did: did,
            })
        }
    }
}

async fn initialize_runtime_home(
    access: &ConfigAccess,
    node: &Arc<gents::defra_node::Node>,
    args: &InitArgs,
    runtime: &dyn NodeIdentity,
    tool_package: ToolPackageArg,
    fresh_binding: Option<gents_protocol::agent_identity::AgentIdentityBinding>,
    choice: Option<&model_choice::ModelChoice>,
) -> Result<InitSummary> {
    let node_did = runtime.did();
    anyhow::ensure!(
        node.node_identity_did() == Some(node_did),
        "initialization runtime identity does not match the node"
    );
    let explicit_backend_id = args
        .backend_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let explicit_backend_name = args
        .backend_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let model_name = match choice {
        Some(choice) => Some(choice.model_name.as_str()),
        None => resolve_init_model_name(args)?,
    };
    let backend = resolve_init_backend_config(args)?;
    let backend_id_was_generated = explicit_backend_id.is_none();
    let backend_id = explicit_backend_id
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| default_backend_id_for_agent(node_did));
    let backend_name = explicit_backend_name
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            if backend_id_was_generated {
                format!("{} backend", args.node_name)
            } else {
                backend_id.clone()
            }
        });
    let existing_node = load_node(node, node_did).await?;
    let existing_default_id = gents_documents::load_default_agent_did(node, node_did).await?;
    let existing_default_agent = match existing_default_id.as_deref() {
        Some(did) => load_agent(node, node_did, did).await?,
        None => None,
    };
    let binding = match &existing_default_agent {
        Some(agent) => agent.identity_binding(),
        None => fresh_binding.context("new agent identity was not provisioned")?,
    };
    gents_store::identity::resolve_agent_identity(runtime, &binding)?;
    let default_agent_did = binding.agent_did.clone();
    if let Some(agent) = existing_default_agent.as_ref() {
        if agent.node_did != node_did {
            anyhow::bail!(
                "Agent {} belongs to {} not {}",
                default_agent_did,
                agent.node_did,
                node_did
            );
        }
    }
    let node_display_name = existing_node
        .as_ref()
        .and_then(|node_document| normalize_optional_string(node_document.display_name.as_deref()))
        .unwrap_or_else(|| args.node_name.clone());
    let node_enabled = existing_node
        .as_ref()
        .map(|node_document| node_document.enabled)
        .unwrap_or(true);
    let tools_id = default_tools_id_for_agent(&default_agent_did);
    let tool_ceiling = tool_ceiling_for_package(tool_package);
    let tool_root = resolve_tool_root_for_package(tool_package, args.tool_root.as_deref())?;
    let explicit_workspace_policy = gents_tools::surface::load_workspace_root_policy(node, None)
        .await?
        .configured;
    let pinned_tool_root = explicit_workspace_policy
        .then(|| tool_root.clone())
        .flatten();
    let backend_auth = backend_auth_for_init(&backend)?;
    let backend_doc = InferenceBackend {
        physical_doc_id: None,
        node_did: node_did.to_string(),
        backend_id: backend_id.clone(),
        name: backend_name.clone(),
        provider_kind: backend.provider_kind,
        openai_wire_api: backend.openai_wire_api,
        endpoint: backend.endpoint.clone(),
        claude_platform: None,
        auth: backend_auth,
        connect_timeout_secs: None,
        discovery_timeout_secs: None,
        client_version: None,
        request_timeout_secs: None,
        max_concurrent: choice
            .and_then(|choice| choice.max_concurrent)
            .or(args.max_concurrent),
        max_queue_depth: Some(args.max_queue_depth),
        enabled: model_name.is_some(),
        tags: Vec::new(),
    };

    let enable_defra_query = init_enable_defra_query(
        tool_package,
        args.enable_defra_query,
        args.disable_defra_query,
    );
    let DefaultAgentDocuments {
        tools,
        context,
        display_name,
        description,
        tags,
        engineer: engineer_documents,
    } = default_agent_documents(
        args,
        tool_package,
        &DefaultAgentIds {
            node_did,
            agent_did: &default_agent_did,
            tools_id: &tools_id,
            context_id: &default_context_id_for_agent(&default_agent_did),
        },
        pinned_tool_root,
    );
    let inference_profile_id = default_inference_profile_id_for_agent(&default_agent_did);
    let inference_execution_id = default_inference_execution_id_for_profile(&inference_profile_id);
    let inference_execution = standard_inference_execution(node_did, &inference_execution_id);
    let mut inference_profile = standard_inference_profile(
        node_did,
        &inference_profile_id,
        &backend_id,
        model_name.unwrap_or_default(),
    );
    inference_profile.execution_id = Some(inference_execution_id);
    let sampling = choice
        .filter(|choice| choice.temperature.is_some() || choice.top_p.is_some())
        .map(|choice| InferenceSampling {
            node_did: node_did.to_string(),
            sampling_id: format!("{inference_profile_id}-sampling"),
            display_name: Some(format!("{backend_name} recommended sampling")),
            temperature: choice.temperature,
            top_p: choice.top_p,
            ..InferenceSampling::default()
        });
    if let Some(choice) = choice {
        inference_profile.reasoning_effort = choice.reasoning_effort;
        inference_profile.context_window = choice.context_window;
        inference_profile.max_output_tokens = choice.max_output_tokens;
        inference_profile.sampling_id = sampling.as_ref().map(|row| row.sampling_id.clone());
    }
    let agent = Agent {
        agent_did: default_agent_did.clone(),
        creation_nonce: binding.creation_nonce,
        node_did: node_did.to_string(),
        display_name: Some(display_name),
        description,
        context_id: Some(context.context_id.clone()),
        inference_profile_id: inference_profile_id.clone(),
        enabled: true,
        tags,
        created_at: Some(chrono::Utc::now().to_rfc3339()),
    };
    if let Some(error) = tools
        .validation_violations()
        .into_iter()
        .chain(wide_open_tools_document(node_did).validation_violations())
        .next()
    {
        return Err(anyhow::anyhow!("seeded Tools document: {error}"));
    }
    inference_execution.validate()?;
    if let Some(sampling) = &sampling {
        sampling.validate()?;
    }
    let wide_open_preset_id = wide_open_tools_id_for_node(node_did);
    let mut documents = vec![
        replacement(Collection::InferenceBackend, &backend_doc)?,
        replacement(Collection::Tools, &tools)?,
        replacement(Collection::AgentContext, &context)?,
        replacement(Collection::InferenceExecution, &inference_execution)?,
    ];
    if let Some(sampling) = &sampling {
        documents.push(replacement(Collection::InferenceSampling, sampling)?);
    }
    documents.extend([
        replacement(Collection::InferenceProfile, &inference_profile)?,
        replacement(Collection::Agent, &agent)?,
        replacement(Collection::Tools, &wide_open_tools_document(node_did))?,
    ]);
    if let Some((surface, own_target)) = &engineer_documents {
        documents.push(replacement(Collection::DatastoreToolSurface, surface)?);
        documents.push(replacement(Collection::AgentTarget, own_target)?);
    }
    publish_home_config(
        access,
        node_did,
        &node_display_name,
        &default_agent_did,
        node_enabled,
        documents,
    )
    .await?;
    if existing_default_agent.is_none() {
        access
            .transact_write("init.provision_engineer", |txn| {
                let default_agent_did = &default_agent_did;
                Box::pin(async move {
                    gents_documents::provision_engineer(txn, node_did, default_agent_did).await
                })
            })
            .await?;
    }

    Ok(InitSummary {
        backend_id,
        backend_name,
        provider_kind: backend.provider_kind,
        endpoint: backend.endpoint,
        api_key: backend.api_key.map(|_| "<redacted>".to_string()),
        api_key_env_var: backend.api_key_env_var,
        model_name: model_name.unwrap_or_default().to_string(),
        max_concurrent: backend_doc.effective_max_concurrent(),
        max_queue_depth: args.max_queue_depth,
        default_agent_did,
        tools_id: tools_id.clone(),
        wide_open_preset_id,
        inference_profile_id,
        tool_package,
        tool_ceiling,
        tool_root: tool_root.map(|path| path.to_string_lossy().to_string()),
        enable_defra_query,
        defra_query_collections: args.defra_query_collections.clone(),
        created_node: existing_node.is_none(),
        created_default_agent: existing_default_agent.is_none(),
    })
}

async fn publish_home_config(
    access: &ConfigAccess,
    node_did: &str,
    display_name: &str,
    default_agent_did: &str,
    enabled: bool,
    documents: Vec<DesiredStateApplyDocument>,
) -> Result<()> {
    let created_by = access
        .actor_did()
        .context("bootstrap requires the client's identity")?;
    access
        .transact_write("init.initialize_runtime_home", |txn| {
            let mut documents = documents.clone();
            let created_by = created_by.clone();
            Box::pin(async move {
                let mut node_document =
                    read_desired_state_record_in_txn(txn, Collection::Node, node_did, node_did)
                        .await?
                        .map(|(_, value)| value)
                        .unwrap_or_else(|| {
                            json!({
                                "node_did": node_did,
                                "created_at": chrono::Utc::now().to_rfc3339(),
                                "created_by": created_by,
                            })
                        });
                node_document["display_name"] = json!(display_name);
                node_document["enabled"] = json!(enabled);
                documents.push(DesiredStateApplyDocument {
                    collection: Collection::Node,
                    add: node_document.clone(),
                    update: node_document,
                });
                documents.push(replacement(
                    Collection::DefaultAgentSelection,
                    &gents_documents::DefaultAgentSelection::new(node_did, default_agent_did),
                )?);
                let mut plan = DesiredStateApplyPlan::new(documents)?;
                gents_inference::operations::admit_plan_in_txn(txn, &mut plan).await?;
                apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
}

fn replacement<T>(collection: Collection, document: &T) -> Result<DesiredStateApplyDocument>
where
    T: serde::Serialize,
{
    let value = serde_json::to_value(document)?;
    Ok(DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    })
}

pub(crate) struct DefaultAgentIds<'a> {
    pub(crate) node_did: &'a str,
    pub(crate) agent_did: &'a str,
    pub(crate) tools_id: &'a str,
    pub(crate) context_id: &'a str,
}

/// The eval subject is made from these too (`gents utils eval subject`).
pub(crate) struct DefaultAgentDocuments {
    pub(crate) tools: Tools,
    pub(crate) context: AgentContext,
    pub(crate) display_name: String,
    pub(crate) description: Option<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) engineer: Option<(DatastoreToolSurfaceDocument, AgentTargetDocument)>,
}

pub(crate) fn default_agent_documents(
    args: &InitArgs,
    tool_package: ToolPackageArg,
    ids: &DefaultAgentIds<'_>,
    pinned_tool_root: Option<PathBuf>,
) -> DefaultAgentDocuments {
    let mut tools = tools_for_package(
        ids.node_did,
        ids.tools_id,
        tool_package,
        pinned_tool_root,
        init_enable_defra_query(
            tool_package,
            args.enable_defra_query,
            args.disable_defra_query,
        ),
        args.defra_query_collections.clone(),
    );
    tools.self_config = Some(engineer_self_config());
    let engineer = args.engineer.then(|| {
        engineer_tools(
            &mut tools,
            ids.node_did,
            ids.agent_did,
            !args.disable_defra_query,
        )
    });
    let display_name = if args.engineer {
        "The Engineer"
    } else {
        "Default"
    };
    let context = AgentContext {
        context_id: ids.context_id.to_owned(),
        node_did: ids.node_did.to_owned(),
        display_name: Some(display_name.to_owned()),
        description: None,
        system_prompt: Some(if args.engineer {
            ENGINEER_SYSTEM_PROMPT.to_string()
        } else {
            standard_system_prompt(tool_package).to_string()
        }),
        tools_id: Some(ids.tools_id.to_owned()),
        compaction_id: None,
        skill_ids: Vec::new(),
        tags: Vec::new(),
    };
    DefaultAgentDocuments {
        tools,
        context,
        display_name: display_name.to_owned(),
        description: args.engineer.then(|| {
            "Builds what you need on this node: apps, automations and teams of agents.".to_owned()
        }),
        tags: if args.engineer {
            vec![gents_tools::builtin::self_config::ENGINEER_AGENT_TAG.to_string()]
        } else {
            Vec::new()
        },
        engineer,
    }
}

pub(crate) fn default_engineer_init() -> Result<(InitArgs, ToolPackageArg)> {
    use clap::Parser as _;

    let Some(Command::Init(args)) = Cli::try_parse_from(["gents", "init", "--engineer"])?.command
    else {
        anyhow::bail!("`gents init --engineer` did not parse as init");
    };
    let tool_package = resolve_initial_tool_package(&args)?;
    Ok((args, tool_package))
}

fn default_tools_id_for_agent(agent_did: &str) -> String {
    format!("{agent_did}-tools")
}

fn default_context_id_for_agent(agent_did: &str) -> String {
    format!("{agent_did}-context")
}

fn tools_for_package(
    node_did: &str,
    tools_id: &str,
    tool_package: ToolPackageArg,
    tool_root: Option<PathBuf>,
    enable_defra_query: bool,
    defra_query_collections: Vec<String>,
) -> Tools {
    let writes = matches!(tool_package, ToolPackageArg::Write | ToolPackageArg::Yolo);
    let host = match tool_package {
        ToolPackageArg::Minimal | ToolPackageArg::Introspection => None,
        ToolPackageArg::Readonly | ToolPackageArg::Write | ToolPackageArg::Yolo => {
            Some(HostTools {
                root: tool_root.map(|path| path.to_string_lossy().to_string()),
                files: Some(FileTools {
                    mode: match tool_package {
                        ToolPackageArg::Readonly => FileToolMode::ReadOnly,
                        _ => FileToolMode::ReadWrite,
                    },
                    ..Default::default()
                }),
                bash: Some(BashTools {
                    mode: match tool_package {
                        ToolPackageArg::Readonly => BashMode::ReadOnly,
                        _ => BashMode::Unrestricted,
                    },
                    execution_mode: match tool_package {
                        ToolPackageArg::Write if cfg!(target_os = "macos") => {
                            Some(CommandExecutionMode::WorkspaceWrite)
                        }
                        ToolPackageArg::Write | ToolPackageArg::Yolo => {
                            Some(CommandExecutionMode::Unrestricted)
                        }
                        _ => None,
                    },
                    background_enabled: writes,
                    ..Default::default()
                }),
                cli: Vec::new(),
                max_instruction_chars: None,
                max_background_tool_calls: None,
            })
        }
    };
    let privileged = !matches!(tool_package, ToolPackageArg::Minimal);
    Tools {
        tools_id: tools_id.to_string(),
        node_did: node_did.to_string(),
        display_name: Some(
            match tool_package {
                ToolPackageArg::Minimal => "Minimal Tools",
                ToolPackageArg::Introspection => "Introspection Tools",
                ToolPackageArg::Readonly => "Standard Read-Only Tools",
                ToolPackageArg::Write => "Standard Write Tools",
                ToolPackageArg::Yolo => "Unrestricted Write Tools (YOLO)",
            }
            .to_string(),
        ),
        host,
        remote: None,
        agents: None,
        built_ins: Some(BuiltInTools {
            enable_goal_tools: privileged.then_some(true),
            enable_goal_creation: Some(writes),
            enable_session_history_tool: None,
            enable_memory_tool: None,
            enable_schema_tool: None,
            enable_p2p_tool: None,
            enable_p2p_mutations: None,
            enable_context_budget: None,
        }),
        datastore: Some(DatastoreTools {
            write_collections: None,
            enable_defra_query: Some(enable_defra_query),
            defra_query_collections: (!defra_query_collections.is_empty())
                .then_some(defra_query_collections),
            datastore_tool_surface_ids: None,
        }),
        integrations: None,
        self_config: None,
        tags: Vec::new(),
        hidden_tool_names: Vec::new(),
    }
}

pub(crate) fn wide_open_tools_document(node_did: &str) -> Tools {
    Tools {
        tools_id: wide_open_tools_id_for_node(node_did),
        node_did: node_did.to_string(),
        display_name: Some("Database queries and context budget".to_string()),
        built_ins: Some(BuiltInTools {
            enable_context_budget: Some(true),
            ..Default::default()
        }),
        datastore: Some(DatastoreTools {
            enable_defra_query: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn engineer_tools(
    tools: &mut Tools,
    node_did: &str,
    agent_did: &str,
    enable_defra_query: bool,
) -> (DatastoreToolSurfaceDocument, AgentTargetDocument) {
    let surface_id = "engineer-mailbox".to_string();
    let own_target = AgentTargetDocument {
        target_id: ENGINEER_TARGET_ID.to_string(),
        node_did: node_did.to_string(),
        target_node_did: node_did.to_string(),
        agent_did: agent_did.to_string(),
        name: ENGINEER_TARGET_ID.to_string(),
        description: Some(
            "Spawn an Engineer subagent in its own session for a focused standalone subtask (research, plugin, page, verification) and return its result."
                .to_string(),
        ),
        tags: Vec::new(),
    };
    tools.agents = Some(AgentTools {
        target_ids: vec![own_target.target_id.clone()],
        enabled: Some(true),
    });
    let built_ins = tools.built_ins.get_or_insert_with(Default::default);
    built_ins.enable_session_history_tool = Some(true);
    built_ins.enable_schema_tool = Some(true);
    built_ins.enable_p2p_tool = Some(true);
    built_ins.enable_p2p_mutations = Some(true);
    let datastore = tools.datastore.get_or_insert_with(Default::default);
    datastore.enable_defra_query = Some(enable_defra_query);
    datastore.datastore_tool_surface_ids = Some(vec![surface_id.clone()]);
    let surface = DatastoreToolSurfaceDocument {
        surface_id,
        node_did: node_did.to_string(),
        display_name: Some("Engineer escalations".to_string()),
        enabled: true,
        entries: Some(vec![SurfaceToolDecl::Create(
            gents_documents::mailbox_write_decl::canonical_mailbox_write_decl(),
        )]),
        created_at: None,
        tags: Vec::new(),
    };
    (surface, own_target)
}

fn wide_open_tools_id_for_node(node_did: &str) -> String {
    format!("{node_did}:wide-open")
}

fn backend_auth_for_init(backend: &ResolvedBackendConfig) -> Result<BackendAuth> {
    if backend.provider_kind.is_node_scoped_oauth() {
        return Ok(BackendAuth::NodeOAuth { account_ref: None });
    }
    match (
        backend.api_key.as_deref(),
        backend.api_key_env_var.as_deref(),
    ) {
        (Some(key), _) => Ok(BackendAuth::ApiKey {
            key: key.to_string(),
        }),
        (None, Some(variable)) => Ok(BackendAuth::Environment {
            variable: variable.to_string(),
        }),
        (None, None) => Ok(BackendAuth::Unauthenticated),
    }
}

fn resolve_initial_tool_package(args: &InitArgs) -> Result<ToolPackageArg> {
    resolve_init_tool_package(
        args.write_tools || (args.engineer && !args.yolo && args.tool_package.is_none()),
        args.yolo,
        args.tool_package,
    )
}

fn resolve_init_tool_package(
    write_tools: bool,
    yolo: bool,
    explicit: Option<ToolPackageArg>,
) -> Result<ToolPackageArg> {
    if yolo {
        return match explicit {
            Some(ToolPackageArg::Yolo) | None => Ok(ToolPackageArg::Yolo),
            Some(other) => anyhow::bail!(
                "--yolo is shorthand for --tool-package yolo; remove --yolo or choose --tool-package {}",
                format_tool_package(other)
            ),
        };
    }
    match (write_tools, explicit) {
        (true, Some(ToolPackageArg::Write)) | (true, None) => Ok(ToolPackageArg::Write),
        (true, Some(other)) => anyhow::bail!(
            "--write is shorthand for --tool-package write; remove --write or choose --tool-package {}",
            format_tool_package(other)
        ),
        (false, Some(package)) => Ok(package),
        (false, None) => Ok(ToolPackageArg::Readonly),
    }
}

fn validate_init_tool_flags(args: &InitArgs, tool_package: ToolPackageArg) -> Result<()> {
    if args.identity_only
        && (args.enable_defra_query
            || args.disable_defra_query
            || !args.defra_query_collections.is_empty())
    {
        anyhow::bail!(
            "--enable-defra-query, --disable-defra-query, and --defra-query-collection cannot be used with --identity-only because no Tools document is written"
        );
    }
    if !args.defra_query_collections.is_empty()
        && (args.disable_defra_query
            || !(package_enables_defra_query(tool_package) || args.enable_defra_query))
    {
        anyhow::bail!(
                "--defra-query-collection requires defra_query to be enabled — pass --enable-defra-query or a tool package that enables it, and do not combine with --disable-defra-query"
            );
    }
    Ok(())
}

fn init_enable_defra_query(
    tool_package: ToolPackageArg,
    enable_defra_query: bool,
    disable_defra_query: bool,
) -> bool {
    (package_enables_defra_query(tool_package) || enable_defra_query) && !disable_defra_query
}

fn package_enables_defra_query(tool_package: ToolPackageArg) -> bool {
    matches!(tool_package, ToolPackageArg::Introspection)
}

fn tool_ceiling_for_package(tool_package: ToolPackageArg) -> ToolCeilingArg {
    match tool_package {
        ToolPackageArg::Minimal | ToolPackageArg::Introspection => ToolCeilingArg::MetaOnly,
        ToolPackageArg::Readonly => ToolCeilingArg::Readonly,
        ToolPackageArg::Write | ToolPackageArg::Yolo => ToolCeilingArg::Readwrite,
    }
}

fn resolve_tool_root_for_package(
    tool_package: ToolPackageArg,
    explicit: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let needs_root = matches!(
        tool_package,
        ToolPackageArg::Readonly | ToolPackageArg::Write | ToolPackageArg::Yolo
    );
    if needs_root || explicit.is_some() {
        Ok(Some(resolve_default_tool_root(explicit)?))
    } else {
        Ok(None)
    }
}

fn standard_inference_profile(
    node_did: &str,
    profile_id: &str,
    backend_id: &str,
    model_name: &str,
) -> InferenceProfile {
    InferenceProfile {
        node_did: node_did.to_string(),
        profile_id: profile_id.to_string(),
        display_name: Some("Default".to_string()),
        description: None,
        backend_id: backend_id.to_string(),
        model_name: model_name.to_string(),
        reasoning_effort: None,
        service_tier: None,
        context_window: None,
        max_output_tokens: None,
        sampling_id: None,
        execution_id: None,
        tags: Vec::new(),
    }
}

fn default_inference_execution_id_for_profile(profile_id: &str) -> String {
    format!("{profile_id}-execution")
}

fn standard_inference_execution(node_did: &str, execution_id: &str) -> InferenceExecution {
    InferenceExecution {
        node_did: node_did.to_string(),
        execution_id: execution_id.to_string(),
        display_name: Some("Default".to_string()),
        ..Default::default()
    }
}

fn default_backend_id_for_agent(node_did: &str) -> String {
    format!("{node_did}:backend")
}

fn standard_system_prompt(tool_package: ToolPackageArg) -> &'static str {
    match tool_package {
        ToolPackageArg::Write | ToolPackageArg::Yolo => STANDARD_READWRITE_SYSTEM_PROMPT,
        ToolPackageArg::Minimal | ToolPackageArg::Introspection | ToolPackageArg::Readonly => {
            STANDARD_READONLY_SYSTEM_PROMPT
        }
    }
}

fn init_next_steps(
    summary: &InitSummary,
    home: &Path,
    codex_logged_in: bool,
    grok_logged_in: bool,
    claude_logged_in: bool,
) -> Vec<String> {
    let mut steps = Vec::new();
    if summary.provider_kind
        == gents_inference::backends::provider::BackendProviderKind::ChatGptCodex
        && !codex_logged_in
    {
        steps.push("gents accounts login codex".to_string());
    }
    if summary.provider_kind
        == gents_inference::backends::provider::BackendProviderKind::XaiGrokOAuth
        && !grok_logged_in
    {
        steps.push("gents accounts login grok".to_string());
    }
    if summary.provider_kind
        == gents_inference::backends::provider::BackendProviderKind::ClaudeCliSubscription
        && !claude_logged_in
    {
        steps.push("gents accounts login claude".to_string());
    }
    let home = crate::shell_word(home);
    if summary.model_name.is_empty() {
        steps.push(format!(
            "No model is selected yet, so the Engineer cannot answer. Run `gents --home {home}` in a terminal to connect one, or use the desktop's Providers settings."
        ));
    } else if is_probably_ollama_endpoint(&summary.endpoint) {
        steps.push(format!("ollama pull {}", summary.model_name));
    } else if is_probably_llama_server_endpoint(&summary.endpoint) {
        steps.push(format!("llama-server -hf {}", summary.model_name));
    }
    steps.push("gents runtime server".to_string());
    steps.push("gents".to_string());
    steps.push(format!(
        "To change the model's address, save the output of `gents config backend show {} --home {home}` without its `_docID`, edit `endpoint`, and load it with `gents config backend set --file <backend.json> --home {home}`.",
        summary.backend_id
    ));
    steps
}

fn is_probably_ollama_endpoint(endpoint: &str) -> bool {
    endpoint.contains("localhost:11434") || endpoint.contains("127.0.0.1:11434")
}

fn is_probably_llama_server_endpoint(endpoint: &str) -> bool {
    endpoint.contains("localhost:8080") || endpoint.contains("127.0.0.1:8080")
}

fn resolve_init_backend_config(args: &InitArgs) -> Result<ResolvedBackendConfig> {
    crate::resolve_backend_config_with_preset(
        args.backend_preset,
        args.resolved_inference_endpoint(),
        args.provider_kind.as_deref(),
        args.openai_wire_api,
        args.api_key.as_deref(),
        args.api_key_env_var.as_deref(),
        BackendResolutionMode::Init,
    )
}

fn resolve_init_model_name(args: &InitArgs) -> Result<Option<&str>> {
    if let Some(explicit) = args.model_name.as_deref() {
        let model_name = explicit.trim();
        if model_name.is_empty() {
            anyhow::bail!("--model-name must not be empty");
        }
        return Ok(Some(model_name));
    }

    // The menu's model is chosen after sign-in, which needs this store to exist first.
    if args.picked_connection.is_some() {
        return Ok(None);
    }

    if let Some(default) = args.preset_default_model_name() {
        return Ok(Some(default));
    }

    if let Some(preset) = args.backend_preset {
        anyhow::bail!(
            "--model-name is required for --backend-preset {} because that preset has no safe default model",
            preset.as_str()
        );
    }

    Ok((!args.engineer).then_some(crate::DEFAULT_INIT_MODEL_NAME))
}

fn resolve_default_tool_root(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }

    std::env::current_dir()
        .ok()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(|| anyhow::anyhow!("unable to determine a default tool root for local tools"))
}

#[cfg(test)]
#[path = "init/inference_seed_tests.rs"]
mod inference_seed_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use gents::runtime::embedded::EmbeddedHome;

    #[test]
    fn default_engineer_and_init_packages_enable_memory_and_allow_opt_out() {
        for package in [
            ToolPackageArg::Minimal,
            ToolPackageArg::Introspection,
            ToolPackageArg::Readonly,
            ToolPackageArg::Write,
            ToolPackageArg::Yolo,
        ] {
            let mut tools =
                tools_for_package("did:key:node", "tools-id", package, None, false, Vec::new());
            assert_eq!(
                tools.built_ins.as_ref().and_then(|b| b.enable_memory_tool),
                None,
                "package {package:?} must leave enable_memory_tool unset"
            );
            let selection = gents_tools::surface::ResolvedToolSelection::from_document(&tools)
                .expect("selection resolves");
            assert!(
                selection.enable_memory_tool,
                "package {package:?} must resolve enable_memory_tool=true"
            );
            let (mailbox_surface, own_target) =
                engineer_tools(&mut tools, "did:key:node", "did:key:agent", false);
            assert_eq!(
                tools.built_ins.as_ref().and_then(|b| b.enable_memory_tool),
                None,
                "engineer_tools must leave enable_memory_tool unset"
            );
            let selection = gents_tools::surface::ResolvedToolSelection::from_document(&tools)
                .expect("engineer selection resolves");
            assert!(
                selection.enable_memory_tool,
                "engineer must resolve enable_memory_tool=true by default"
            );
            let surface_config =
                gents_tools::surface::AgentToolSurfaceConfig::from_tools_documents(
                    "did:key:agent",
                    &tools,
                    std::slice::from_ref(&mailbox_surface),
                    std::slice::from_ref(&own_target),
                    &gents_tools::surface::ToolCeiling::readonly(),
                    Vec::new(),
                )
                .expect("engineer surface config resolves");
            assert!(surface_config.memory_tool_requested());
            let surface = surface_config.resolve_with_agent_tools_for_runtime_availability(
                gents_tools::surface::RuntimeToolAvailability::from_online_mcp_services(Vec::<
                    String,
                >::new(
                )),
                gents_documents::AgentToolConfig::default(),
            );
            assert!(
                surface
                    .tool_names()
                    .iter()
                    .any(|name| name == gents_protocol::tool_names::MEMORY_TOOL_NAME),
                "default engineer must include memory tool: {:?}",
                surface.tool_names()
            );

            tools
                .built_ins
                .get_or_insert_with(Default::default)
                .enable_memory_tool = Some(false);
            let disabled_selection =
                gents_tools::surface::ResolvedToolSelection::from_document(&tools)
                    .expect("opt-out selection resolves");
            assert!(
                !disabled_selection.enable_memory_tool,
                "explicit enable_memory_tool=false must disable memory"
            );
            let disabled_config =
                gents_tools::surface::AgentToolSurfaceConfig::from_tools_documents(
                    "did:key:agent",
                    &tools,
                    &[mailbox_surface],
                    &[own_target],
                    &gents_tools::surface::ToolCeiling::readonly(),
                    Vec::new(),
                )
                .expect("opt-out engineer surface config resolves");
            assert!(!disabled_config.memory_tool_requested());
            let disabled_surface = disabled_config
                .resolve_with_agent_tools_for_runtime_availability(
                    gents_tools::surface::RuntimeToolAvailability::from_online_mcp_services(Vec::<
                        String,
                    >::new(
                    )),
                    gents_documents::AgentToolConfig::default(),
                );
            assert!(
                !disabled_surface
                    .tool_names()
                    .iter()
                    .any(|name| name == gents_protocol::tool_names::MEMORY_TOOL_NAME),
                "explicit opt-out must exclude memory tool: {:?}",
                disabled_surface.tool_names()
            );
        }
    }

    #[test]
    fn the_database_and_context_preset_is_labelled_by_what_it_grants() {
        assert_eq!(
            wide_open_tools_document("did:key:example"),
            Tools {
                tools_id: "did:key:example:wide-open".to_string(),
                node_did: "did:key:example".to_string(),
                display_name: Some("Database queries and context budget".to_string()),
                built_ins: Some(BuiltInTools {
                    enable_context_budget: Some(true),
                    ..Default::default()
                }),
                datastore: Some(DatastoreTools {
                    enable_defra_query: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }
        );
    }

    #[tokio::test]
    async fn identity_failure_does_not_consume_fresh_bootstrap() {
        let temp = tempfile::tempdir().unwrap();
        let owner = KeyIdentity::load_or_create(temp.path().join("owner.key"), None).unwrap();
        let home = temp.path().join("home");
        let data = default_data_dir(&home);
        let lock = lock_init_store(&home, &data, false).await.unwrap();
        let obstruction = temp.path().join("not-a-directory");
        fs::write(&obstruction, b"file").unwrap();
        let bad_key = obstruction.join("identity.key");
        let options = || IdentityOnlyHomeOptions {
            home: &home,
            node_name: "identity-retry",
            key_path: Some(&bad_key),
            identity_backend: IdentityBackendArg::File,
            keychain_label: None,
            secure_enclave_label: None,
            tool_package: ToolPackageArg::Readonly,
            tool_root: None,
            reset: false,
            store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice::File,
            store_lock: &lock,
            owner: owner.did(),
            client_identity: None,
            registry: None,
        };
        assert!(write_identity_only_home_metadata(options()).await.is_err());
        assert!(!home.join(BOOTSTRAP_CONSUMED_FILE_NAME).exists());
        fs::remove_file(&obstruction).unwrap();
        write_identity_only_home_metadata(options()).await.unwrap();
        assert!(home.join(BOOTSTRAP_CONSUMED_FILE_NAME).exists());
    }

    #[tokio::test]
    async fn an_identity_only_home_protects_its_fresh_store_for_later_openers() {
        let temp = tempfile::tempdir().unwrap();
        let owner = KeyIdentity::load_or_create(temp.path().join("owner.key"), None).unwrap();
        let home = temp.path().join("home");
        let data = default_data_dir(&home);
        let lock = lock_init_store(&home, &data, false).await.unwrap();
        let summary = write_identity_only_home_metadata(IdentityOnlyHomeOptions {
            home: &home,
            node_name: "identity-only",
            key_path: None,
            identity_backend: IdentityBackendArg::File,
            keychain_label: None,
            secure_enclave_label: None,
            tool_package: ToolPackageArg::Readonly,
            tool_root: None,
            reset: false,
            store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice::File,
            store_lock: &lock,
            owner: owner.did(),
            client_identity: None,
            registry: None,
        })
        .await
        .unwrap();
        let key = gents_store::local::store_key::open_home_store_key(&home, &data)
            .await
            .unwrap();
        let config = read_init_config(&home).unwrap().unwrap();
        let runtime =
            gents_service::home_state::load_initialized_home_identity(&home, &config).unwrap();
        assert_eq!(runtime.did(), summary.node_did);
        let preflight =
            gents_store::local::backend_protection::ProtectedBackendStore::open(&data, &key, &lock)
                .await
                .expect("the identity-only store carries fresh provenance")
                .preflight(
                    &key,
                    &runtime,
                    gents_store::local::document_acp::DocumentAcp::Local,
                )
                .await
                .expect("the protected store is bound to the home's Node DID");
        let (node, _admission) = gents::runtime::node_start::start_node(
            preflight,
            &key,
            runtime,
            None,
            None,
            gents_tools::surface::ToolCeiling::meta_only(),
            &home,
        )
        .await
        .unwrap();
        let owned = ConfigAccess::local_as(node.clone(), identity::Did::new(owner.did()).unwrap())
            .collection_version(gents_protocol::schemas::NODE_NAME)
            .await;
        node.shutdown().await.unwrap();
        assert!(
            owned.unwrap().is_some(),
            "the init User administers the identity-only node"
        );
        assert!(
            home.join(BOOTSTRAP_CONSUMED_FILE_NAME).exists(),
            "the bootstrap reservation is consumed"
        );
    }

    async fn overwrite(
        home: &Path,
        user_home: &Path,
    ) -> Result<gents_store::local::home::StoreLock> {
        lock_init_store_for_user(home, &home.join("data"), true, Some(user_home)).await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_overwrite_never_wipes_the_user_home_through_an_alias() {
        let temp = tempfile::tempdir().unwrap();
        let user_home = temp.path().join("user");
        fs::create_dir_all(user_home.join("Documents")).unwrap();
        fs::write(user_home.join("Documents/precious"), "keep").unwrap();
        let link = temp.path().join("gents-home");
        std::os::unix::fs::symlink(&user_home, &link).unwrap();

        for alias in [
            link.clone(),
            user_home.join("."),
            user_home.join("Documents").join(".."),
            temp.path().to_path_buf(),
        ] {
            let error = overwrite(&alias, &user_home)
                .await
                .expect_err("the user home and its ancestors are never overwritten")
                .to_string();
            assert!(error.contains("user home"), "{alias:?}: {error}");
        }
        assert_eq!(
            fs::read_to_string(user_home.join("Documents/precious")).unwrap(),
            "keep"
        );
        assert!(
            !user_home.join("data").exists(),
            "nothing is created before the home is validated"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_overwrite_refuses_a_data_directory_linked_out_of_the_home() {
        let temp = tempfile::tempdir().unwrap();
        let user_home = temp.path().join("user");
        fs::create_dir_all(&user_home).unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let external = temp.path().join("real-data");
        fs::create_dir_all(&external).unwrap();
        fs::write(external.join("MANIFEST"), "store").unwrap();
        std::os::unix::fs::symlink(&external, home.join("data")).unwrap();

        let error = overwrite(&home, &user_home)
            .await
            .expect_err("a linked data directory is refused");
        assert!(error.to_string().contains("symlink"), "{error}");
        assert!(external.join("MANIFEST").is_file());
        assert!(fs::symlink_metadata(home.join("data"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_overwrite_through_a_linked_home_keeps_one_lock() {
        let temp = tempfile::tempdir().unwrap();
        let user_home = temp.path().join("user");
        fs::create_dir_all(&user_home).unwrap();
        let real = temp.path().join("real-home");
        fs::create_dir_all(real.join("data")).unwrap();
        fs::write(real.join("init.json"), "{}").unwrap();
        let link = temp.path().join("link-home");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let held = overwrite(&link, &user_home)
            .await
            .expect("a dedicated linked home is overwritten");
        assert!(!real.join("init.json").exists());
        assert!(real.join("data").is_dir());
        for alias in [link.join("data"), real.join("data")] {
            assert!(
                gents_store::local::home::lock_store(&real, &alias).is_err(),
                "{alias:?} takes the lock init holds"
            );
        }
        drop(held);
    }

    #[tokio::test]
    async fn an_overwrite_is_refused_when_the_user_home_is_unknown_or_unresolvable() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("data")).unwrap();
        fs::write(home.join("init.json"), "{}").unwrap();
        for unknown in [None, Some(Path::new(""))] {
            let error = lock_init_store_for_user(&home, &home.join("data"), true, unknown)
                .await
                .expect_err("an overwrite needs a known user home")
                .to_string();
            assert!(error.contains("cannot be determined"), "{error}");
        }
        let missing = temp.path().join("missing-user-home");
        let error = lock_init_store_for_user(&home, &home.join("data"), true, Some(&missing))
            .await
            .expect_err("an unresolvable user home is not compared lexically");
        assert!(
            format!("{error:#}").contains("cannot be resolved"),
            "{error:#}"
        );
        assert!(home.join("init.json").is_file(), "nothing was wiped");
        lock_init_store_for_user(&home, &home.join("data"), false, None)
            .await
            .expect("init without an overwrite does not need the user home");
    }

    #[tokio::test]
    async fn init_holds_the_store_lock_until_it_finishes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = home.join("data");
        let held = lock_init_store(&home, &data, false)
            .await
            .expect("init locks a fresh store");
        assert!(data.is_dir());
        assert!(
            gents_store::local::home::lock_store(&home, &data).is_err(),
            "a runtime cannot open the store while init runs"
        );
        drop(held);
        gents_store::local::home::lock_store(&home, &data).expect("init releases the store");
    }

    #[tokio::test]
    async fn an_overwrite_wipes_under_the_lock_and_keeps_excluding_others() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let data = home.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("MANIFEST"), "store").unwrap();
        fs::write(home.join("init.json"), "{}").unwrap();

        let user_home = temp.path().join("user");
        fs::create_dir_all(&user_home).unwrap();
        let runtime = gents_store::local::home::lock_store(&home, &data).unwrap();
        assert!(
            overwrite(&home, &user_home).await.is_err(),
            "a store a runtime has open is not wiped"
        );
        assert!(data.join("MANIFEST").is_file());
        drop(runtime);

        let held = overwrite(&home, &user_home)
            .await
            .expect("an idle home is overwritten");
        assert!(!data.join("MANIFEST").exists());
        assert!(!home.join("init.json").exists());
        assert!(data.is_dir());
        assert!(
            held.path().is_file(),
            "the held lock file survives the wipe"
        );
        assert!(
            gents_store::local::home::lock_store(&home, &data).is_err(),
            "the lock init holds is the one a runtime would take"
        );
    }

    async fn initialized_runtime_home(
        engineer: bool,
    ) -> (
        EmbeddedHome,
        tempfile::TempDir,
        gents_protocol::agent_identity::AgentIdentityBinding,
        InitSummary,
    ) {
        let home = EmbeddedHome::create_temp("init-test").await.unwrap();
        let identity = home.node_identity.clone();
        let owner = home.did().to_owned();
        let node = home.node.clone();
        let graphql = home.graphql_endpoint().to_owned();
        let user_home = tempfile::tempdir().unwrap();
        let user = KeyIdentity::load_or_create(user_home.path().join("user.key"), None).unwrap();
        let binding = provision_fresh_home(&node, identity.as_ref(), user.did())
            .await
            .unwrap();
        let access = gents_host::test_support::user_access(&graphql, &user);
        let mut args = init_args();
        args.engineer = engineer;
        let tool_package = resolve_initial_tool_package(&args).unwrap();
        let summary = initialize_runtime_home(
            &access,
            &node,
            &args,
            identity.as_ref(),
            tool_package,
            Some(binding.clone()),
            None,
        )
        .await
        .expect("a fresh home initializes");
        gents_inference::backends::registry::set_backend_probe_status_with_last_probe_as(
            &gents_store::config_client::ConfigAccess::local(node),
            &owner,
            &summary.backend_id,
            gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        (home, user_home, binding, summary)
    }

    #[tokio::test]
    async fn the_engineer_starts_at_default_max_turns_and_can_update_them() {
        let (home, _user_home, binding, summary) = initialized_runtime_home(false).await;
        let identity = home.node_identity.clone();
        let owner = home.did().to_owned();
        let node = home.node.clone();
        let load_default = || {
            let (node, identity, admission, agent_did) = (
                node.clone(),
                identity.clone(),
                home.backend_admission(),
                summary.default_agent_did.clone(),
            );
            async move {
                gents::Gents::from_default_agent_documents(
                    node,
                    identity,
                    gents::DocumentRuntimeOptions {
                        backend_admission: Some(admission),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .agents()
                .iter()
                .find(|resolved| resolved.agent.agent_did == agent_did)
                .expect("init default agent resolves")
                .clone()
            }
        };

        let initial = load_default().await;
        assert_eq!(
            initial.agent.max_turns,
            gents_inference::resolved::DEFAULT_MAX_TURNS
        );
        assert_eq!(initial.agent.max_turns, 1_000);
        assert_eq!(
            initial.agent.max_turns_provenance,
            gents_inference::resolved::MaxTurnsProvenance::Default
        );

        let agent_identity =
            gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding).unwrap();
        let categories = engineer_self_config()
            .self_config_categories
            .expect("the configurator grant names its categories");
        assert!(categories.iter().any(|category| category == "profile"));
        let tools = gents_tools::builtin::self_config::build_self_config_tools(
            std::sync::Arc::default(),
            node.clone(),
            owner,
            Some(agent_identity),
            &gents_tools::surface::SelfConfigToolConfig {
                enabled: true,
                agent_did: summary.default_agent_did.clone(),
                categories: categories.into_iter().collect(),
                ..Default::default()
            },
            std::sync::Arc::new(gents_toolcalls::plugin::executor::PluginExecutor::default()),
            std::sync::Arc::new(gents_automation::triggers::task_run::TaskRuns),
        );
        let config = tools
            .iter()
            .find(|tool| tool.name() == gents_protocol::tool_names::CONFIG_TOOL_NAME)
            .expect("the configurator registers its config tool");
        config
            .call(
                json!({"argv":["profile","edit","execution","--set","max_turns=250"]}).to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("a freshly initialized home binds an execution the configurator can edit");

        let resolved = load_default().await;
        assert_eq!(resolved.agent.max_turns, 250);
        assert_eq!(
            resolved.agent.max_turns_provenance,
            gents_inference::resolved::MaxTurnsProvenance::ExecutionProfile
        );
    }

    async fn explain_initialized_default_agent(
        engineer: bool,
    ) -> gents_tools::surface::ToolSurfaceExplanation {
        let (home, _user_home, _binding, summary) = initialized_runtime_home(engineer).await;
        let owner = home.did().to_owned();
        let agent = gents::Gents::from_default_agent_documents(
            home.node.clone(),
            home.node_identity.clone(),
            gents::DocumentRuntimeOptions {
                backend_admission: Some(home.backend_admission()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        agent
            .agents()
            .iter()
            .find(|resolved| resolved.agent.agent_did == summary.default_agent_did)
            .expect("init default agent resolves")
            .tools
            .explain_with_runtime(
                false,
                &owner,
                &std::iter::once(summary.default_agent_did.clone()).collect(),
            )
    }

    #[tokio::test]
    async fn a_fresh_engineer_gets_agent_new_and_p2p_and_other_presets_do_not() {
        let db = gents_protocol::tool_names::DB_TOOL_NAME;

        let engineer = explain_initialized_default_agent(true).await;
        assert!(
            engineer.tool_names.iter().any(|name| name == "agent"),
            "{:?}",
            engineer.tool_names
        );
        assert!(
            engineer.tool_names.iter().any(|name| name == db),
            "{:?}",
            engineer.tool_names
        );
        let effective = &engineer.policy.effective["p2p"];
        assert!(
            effective.iter().any(|entry| entry == "mutate:true"),
            "{effective:?}"
        );

        let default = explain_initialized_default_agent(false).await;
        assert!(
            !default.tool_names.iter().any(|name| name == "agent"),
            "{:?}",
            default.tool_names
        );
        assert!(
            !default.policy.effective["p2p"]
                .iter()
                .any(|entry| entry == "read:true"),
            "{:?}",
            default.policy.effective["p2p"]
        );
    }

    #[tokio::test]
    async fn failed_init_publishes_no_default_agent() {
        let temp = tempfile::tempdir().unwrap();
        let identity = KeyIdentity::load_or_create(temp.path().join("node.key"), None).unwrap();
        let owner = identity.did().to_owned();
        let owner = owner.as_str();
        let (node, graphql) = gents_host::test_support::served_node(
            gents::defra_node::Node::builder().with_node_identity_did(owner),
        )
        .await;
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();
        let user_home = tempfile::tempdir().unwrap();
        let user = KeyIdentity::load_or_create(user_home.path().join("user.key"), None).unwrap();
        let binding = provision_fresh_home(&node, &identity, user.did())
            .await
            .unwrap();
        let access = gents_host::test_support::user_access(&graphql, &user);
        let default = binding.agent_did.as_str();
        let backend = json!({"node_did":owner,"backend_id":"backend","name":"Local",
            "provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1",
            "auth":{"kind":"unauthenticated"}});
        let profile = json!({"node_did":owner,"profile_id":"profile","backend_id":"backend",
            "model_name":"model"});
        let agent = |enabled: bool| {
            json!({"node_did":owner,"agent_did":default,
                "creation_nonce":binding.creation_nonce,
                "inference_profile_id":"profile","enabled":enabled})
        };
        let entry = |collection, value: serde_json::Value| DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        };
        let node_document = || async { load_node(&node, owner).await.unwrap() };

        let missing = vec![
            entry(Collection::InferenceBackend, backend.clone()),
            entry(Collection::InferenceProfile, profile.clone()),
        ];
        assert!(
            publish_home_config(&access, owner, "Agent", default, true, missing)
                .await
                .is_err()
        );
        assert_eq!(node_document().await, None);
        let disabled = vec![
            entry(Collection::InferenceBackend, backend.clone()),
            entry(Collection::InferenceProfile, profile.clone()),
            entry(Collection::Agent, agent(false)),
        ];
        let error = publish_home_config(&access, owner, "Agent", default, true, disabled)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("must be enabled"),
            "{error:#}"
        );
        assert_eq!(node_document().await, None);

        let complete = vec![
            entry(Collection::InferenceBackend, backend),
            entry(Collection::InferenceProfile, profile),
            entry(Collection::Agent, agent(true)),
        ];
        publish_home_config(&access, owner, "Agent", default, true, complete)
            .await
            .unwrap();
        assert_eq!(
            gents_documents::load_default_agent_did(&node, owner)
                .await
                .unwrap()
                .as_deref(),
            Some(default)
        );
    }

    async fn initialize_disposable_home(home: &Path, empty_model: bool) -> Result<Value> {
        let mut args = init_args();
        args.home = Some(home.to_path_buf());
        args.inference_endpoint = Some("http://127.0.0.1:9/v1".into());
        args.provider_kind = Some("OpenAiCompatible".into());
        args.api_key = Some("unused-init-test-key".into());
        if empty_model {
            args.model_name = Some(String::new());
        }
        init_home(args).await
    }

    #[tokio::test]
    async fn fresh_init_writes_backend_metadata_with_the_installed_schema() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        initialize_disposable_home(&home, false).await?;

        let stored = read_init_config(&home)?.context("initialized home missing configuration")?;
        let identity = gents_service::home_state::load_initialized_home_identity(&home, &stored)?;
        let data = default_data_dir(&home);
        let _claim = lock_init_store(&home, &data, false).await?;
        let node = Arc::new(
            crate::persistent_node_builder(&home, &data)
                .await?
                .with_node_identity_did(identity.did())
                .with_node_acp_enabled()
                .build()
                .await?,
        );
        let access = ConfigAccess::local(node.clone());
        let response = access.execute("{ InferenceBackendMetadata { node_did backend_id auth_kind credential_id credential_version endpoint } }").await?;
        let rows = gents_protocol::graphql::graphql_rows_from_response(
            &response,
            "InferenceBackendMetadata",
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["auth_kind"], "credential");
        assert!(!rows[0].to_string().contains("unused-init-test-key"));
        let bundle = crate::build_config_export_bundle(&access, identity.did()).await?;
        assert_eq!(bundle.config.inference_backends.len(), 1);
        assert!(matches!(
            &bundle.config.inference_backends[0].auth,
            gents_documents::BackendAuth::Credential { .. }
        ));
        assert!(!serde_json::to_string(&bundle)?.contains("unused-init-test-key"));
        let desired = crate::desired_state::manifest_from_export_bundle(&bundle)?;
        assert!(crate::build_desired_state_live_bundle(&access, &desired)
            .await?
            .is_some());
        for field in ["auth", "catalogs", "probe_status", "last_probe"] {
            assert!(
                access
                    .execute(&format!("{{ InferenceBackendMetadata {{ {field} }} }}"))
                    .await
                    .is_err(),
                "legacy field {field} is not metadata"
            );
        }
        node.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn fresh_backend_baseline_commits_before_http_is_started() -> Result<()> {
        for case in gents_lean_vocab::families::household_fresh_backend_origin::cases() {
            let directory = tempfile::tempdir()?;
            let data = directory.path().join("data");
            let lock = lock_init_store(directory.path(), &data, false).await?;
            let foreign_home = directory.path().join("foreign");
            let foreign_lock = if case.input.locked {
                None
            } else {
                let foreign_data = foreign_home.join("data");
                Some(lock_init_store(&foreign_home, &foreign_data, false).await?)
            };
            assert!(tokio::fs::read_dir(&data)
                .await?
                .next_entry()
                .await?
                .is_none());
            if !case.input.empty {
                tokio::fs::write(data.join("stray"), b"not fresh").await?;
            }
            let key = gents_store::local::store_key::StoreKey::from_host(&[7; 32])?;
            let path = directory.path().join("node.key");
            let owner_path = directory.path().join("owner.key");
            let (runtime, owner) =
                tokio::task::spawn_blocking(move || -> Result<(Arc<dyn NodeIdentity>, String)> {
                    Ok((
                        Arc::new(KeyIdentity::load_or_create(path, None)?),
                        KeyIdentity::load_or_create(owner_path, None)?
                            .did()
                            .to_owned(),
                    ))
                })
                .await??;
            let did = runtime.did().to_owned();
            let initialized =
                match gents_store::local::backend_protection::FreshBackendStore::observe(
                    &data,
                    foreign_lock.as_ref().unwrap_or(&lock),
                )
                .await
                {
                    Ok(fresh) => fresh
                        .initialize(
                            &key,
                            &runtime,
                            &identity::Did::new(owner)?,
                            gents_store::local::document_acp::DocumentAcp::Local,
                        )
                        .await
                        .is_ok(),
                    Err(_) => false,
                };
            case.check(initialized);
            if !initialized {
                continue;
            }
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await?
                .into_std()?;
            let node = gents_store::local::store_key::persistent_builder(
                &data,
                &key,
                gents_store::local::storage_backend::StoreMemory::SERVER,
            )?
            .with_node_identity_did(did)
            .with_http(gents::defra_node::HttpConfig::with_listener(listener)?)
            .build()
            .await?;
            let collection = node
                .get_collection(gents_protocol::schemas::INFERENCE_BACKEND_NAME)?
                .context("legacy backend baseline missing")?;
            assert!(collection.policy.is_some_and(|policy| policy.id
                == gents_protocol::schemas::HomePolicyIds::node_store()
                    .id(gents_protocol::schemas::BuiltInPolicy::Household)
                && policy.resource_name == "secret_configuration"));
            node.shutdown().await?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fresh_init_grants_native_operations_once_without_regranting_revocation() {
        use std::os::unix::fs::PermissionsExt;
        for case in gents_lean_vocab::families::node_provisioning_bootstrap_grant::cases() {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().join("home");
            let data = default_data_dir(&home);
            let marker = home.join(BOOTSTRAP_CONSUMED_FILE_NAME);
            fs::create_dir_all(&home).unwrap();
            if !case.input.fresh_evidence {
                fs::write(&marker, b"").unwrap();
            }
            if !case.input.store_empty_observed {
                fs::create_dir_all(&data).unwrap();
                fs::write(data.join("stray"), b"not fresh").unwrap();
            }
            let holder = if case.input.exclusive {
                None
            } else {
                Some(lock_init_store(&home, &data, false).await.unwrap())
            };
            if !case.input.reservation_durable {
                fs::set_permissions(&home, fs::Permissions::from_mode(0o300)).unwrap();
            }
            let initialized = initialize_disposable_home(&home, false).await;
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            drop(holder);
            let granted = match initialized {
                Ok(initial) => fresh_init_grants_and_keeps_revocation(&home, &initial).await,
                Err(error) => {
                    assert!(
                        !data.join("MANIFEST").exists(),
                        "{}: {error:#}",
                        case.input.name
                    );
                    false
                }
            };
            case.check(granted);
        }
    }

    async fn fresh_init_grants_and_keeps_revocation(home: &Path, initial: &Value) -> bool {
        use gents_store::config_client::NodePermission;
        use gents_store::identity::{GrantSet, Recipient};
        let home = home.to_path_buf();
        let stored = read_init_config(&home).unwrap().unwrap();
        let identity =
            gents_service::home_state::load_initialized_home_identity(&home, &stored).unwrap();
        let client =
            gents_store::client_journal::principal_identity::PrincipalIdentity::load_or_create(
                &gents_service::home_state::cli_identity_paths(&home).unwrap(),
            )
            .await
            .unwrap();
        let agent = identity::Did::new(initial["default_agent_did"].as_str().unwrap()).unwrap();
        let client_did = identity::Did::new(client.did()).unwrap();
        let data = default_data_dir(&home);
        let claim = lock_init_store(&home, &data, false).await.unwrap();
        let node = Arc::new(
            crate::persistent_node_builder(&home, &data)
                .await
                .unwrap()
                .with_node_identity_did(identity.did())
                .with_node_acp_enabled()
                .build()
                .await
                .unwrap(),
        );
        let runtime = ConfigAccess::claimed_local_as(
            node.clone(),
            claim,
            identity::Did::new(identity.did()).unwrap(),
        )
        .unwrap();
        let owner = ConfigAccess::local_as(node.clone(), client_did.clone());
        let worker = ConfigAccess::local_as(node.clone(), agent.clone());
        let expected_root =
            gents_session::workspace::root_resolution::resolve_configured_tool_root(Path::new(
                initial["tool_root"].as_str().unwrap(),
            ))
            .unwrap();
        let roots = worker
            .execute("{ WorkspaceRoot { _docID root_path enabled } }")
            .await
            .unwrap();
        let roots = roots["data"]["WorkspaceRoot"].as_array().unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0]["root_path"], expected_root.to_str().unwrap());
        assert_eq!(roots[0]["enabled"], true);
        let root_doc = roots[0]["_docID"].as_str().unwrap().to_owned();
        let root_owner = runtime
            .transact_readonly("init.test.root_owner", |txn| {
                let root_doc = &root_doc;
                Box::pin(async move {
                    txn.document_owners("WorkspaceRoot", std::slice::from_ref(root_doc))
                        .await
                })
            })
            .await
            .unwrap();
        assert_eq!(root_owner[0].owner.as_ref(), Some(&client_did));
        let node_row = runtime.execute("{ Node { _docID } }").await.unwrap();
        let doc = node_row["data"]["Node"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let observed = runtime
            .transact_readonly("init.test.owner", |txn| {
                let doc = doc.clone();
                Box::pin(async move { txn.document_owners("Node", &[doc]).await })
            })
            .await
            .unwrap();
        assert_eq!(observed[0].owner.as_ref(), Some(&client_did));
        let agent_row = runtime
            .execute("{ Agent { _docID agent_did creation_nonce } }")
            .await
            .unwrap();
        let rows = agent_row["data"]["Agent"].as_array().unwrap();
        let row = rows
            .iter()
            .find(|row| row["agent_did"].as_str() == Some(agent.as_str()))
            .unwrap();
        let binding = gents_protocol::agent_identity::AgentIdentityBinding {
            agent_did: agent.to_string(),
            creation_nonce: row["creation_nonce"].as_str().unwrap().to_owned(),
        };
        assert_eq!(
            gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding)
                .unwrap()
                .did(),
            agent.as_str()
        );
        let agent_doc = row["_docID"].as_str().unwrap().to_owned();
        let agent_owner = runtime
            .transact_readonly("init.test.agent_owner", |txn| {
                let agent_doc = &agent_doc;
                Box::pin(async move {
                    txn.document_owners("Agent", std::slice::from_ref(agent_doc))
                        .await
                })
            })
            .await
            .unwrap();
        assert_eq!(agent_owner[0].owner.as_ref(), Some(&client_did));
        assert!(owner.execute("{ Node { _docID } }").await.unwrap()["data"]["Node"].is_array());
        assert!(
            worker.execute("{ AgentRequest { _docID } }").await.unwrap()["data"]["AgentRequest"]
                .is_array()
        );
        let holds = |did: identity::Did, sets: Vec<GrantSet>| {
            let node = node.clone();
            async move {
                for set in sets {
                    if set.native_admin() && !node.nac_manager().is_admin(&did).await.unwrap() {
                        return false;
                    }
                    for permission in set.permissions() {
                        if !node
                            .nac_manager()
                            .check_permission(&did, *permission)
                            .await
                            .unwrap()
                        {
                            return false;
                        }
                    }
                }
                true
            }
        };
        let client_sets = GrantSet::for_recipient(Recipient::InitUser).direct.to_vec();
        let default_agent = GrantSet::for_recipient(Recipient::DefaultAgent);
        let agent_direct = default_agent.direct.to_vec();
        let mut agent_sets = agent_direct.clone();
        agent_sets.extend(default_agent.projected);
        let granted = holds(client_did.clone(), client_sets.clone()).await
            && holds(agent.clone(), agent_sets).await;
        // The init User owns NAC, whose admin native never revokes; the
        // default Agent's direct grants are what revocation withdraws.
        for set in &agent_direct {
            set.revoke(&runtime, &agent).await.unwrap();
        }
        // Only the direct grants are revoked: live documents keep projecting
        // the Agent baseline and the configured tools' node operations (the
        // self-config categories project `delete-dac-relation`), and native
        // admission reads the union. NAC relations are never projected.
        let mut after_revoke = Vec::new();
        for permission in GrantSet::PolicyDelegate.permissions() {
            let held = node
                .nac_manager()
                .check_permission(&agent, *permission)
                .await
                .unwrap();
            if matches!(
                permission,
                NodePermission::NacRelationAdd
                    | NodePermission::NacRelationDelete
                    | NodePermission::NacStatus
            ) {
                assert!(!held, "direct {} must be revoked", permission.as_str());
            }
            after_revoke.push((*permission, held));
        }
        node.shutdown().await.unwrap();
        drop(owner);
        drop(worker);
        drop(runtime);
        drop(node);
        initialize_disposable_home(&home, false)
            .await
            .expect("the init User keeps owning NAC, so setting the home up again succeeds");
        let node = Arc::new(
            crate::persistent_node_builder(&home, &data)
                .await
                .unwrap()
                .with_node_identity_did(identity.did())
                .with_node_acp_enabled()
                .build()
                .await
                .unwrap(),
        );
        assert_eq!(
            node.nac_manager().owner().await.as_ref(),
            Some(&client_did),
            "the init User keeps owning NAC across reinit"
        );
        for (permission, held) in after_revoke {
            assert_eq!(
                node.nac_manager()
                    .check_permission(&agent, permission)
                    .await
                    .unwrap(),
                held,
                "revocation of {} must survive reinit",
                permission.as_str()
            );
        }
        node.shutdown().await.unwrap();
        granted
    }

    #[tokio::test]
    async fn init_then_first_runtime_start_projects_engineer_tools() {
        use gents_store::config_client::NodePermission;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let initial = initialize_disposable_home(&home, false).await.unwrap();
        let stored = read_init_config(&home).unwrap().unwrap();
        let identity =
            gents_service::home_state::load_initialized_home_identity(&home, &stored).unwrap();
        let agent = identity::Did::new(initial["default_agent_did"].as_str().unwrap()).unwrap();
        let data = default_data_dir(&home);
        let _claim = lock_init_store(&home, &data, false).await.unwrap();
        let ceiling = gents_host::tool_ceiling::host_tool_ceiling(
            stored.tool_ceiling,
            stored.tool_root.as_deref().map(Path::new),
        )
        .unwrap();
        let node = Arc::new(
            crate::persistent_node_builder(&home, &data)
                .await
                .unwrap()
                .with_document_projector(
                    gents_store::local::document_projector(
                        identity.clone(),
                        std::sync::Arc::new(ceiling),
                        gents_protocol::schemas::HomePolicyIds::node_store(),
                    )
                    .unwrap(),
                )
                .with_node_identity_did(identity.did())
                .with_node_acp_enabled()
                .build()
                .await
                .expect("the actorless startup reconcile finds every Engineer source edge"),
        );
        assert!(
            node.nac_manager()
                .check_permission(&agent, NodePermission::DocumentDelete)
                .await
                .unwrap(),
            "the Engineer's self-config source is projected at init"
        );
        node.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn consumed_bootstrap_reservation_is_not_replayed() {
        use std::os::unix::fs::PermissionsExt;
        for case in gents_lean_vocab::families::node_provisioning_reservation::cases() {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().join("home");
            fs::create_dir_all(&home).unwrap();
            if !case.input.created {
                fs::write(home.join(BOOTSTRAP_CONSUMED_FILE_NAME), b"").unwrap();
            }
            if !case.input.directory_synced {
                fs::set_permissions(&home, fs::Permissions::from_mode(0o300)).unwrap();
            }
            let confirmed = if case.input.created && !case.input.file_synced {
                reserve_fresh_bootstrap_with(&home, |_marker| async {
                    Err(std::io::Error::other(
                        "the home's filesystem failed the marker sync",
                    ))
                })
                .await
                .is_ok()
            } else {
                reserve_fresh_bootstrap(&home).await.is_ok()
            };
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            if !confirmed {
                let error = initialize_disposable_home(&home, false).await.unwrap_err();
                assert!(
                    format!("{error:#}").contains("bootstrap was already attempted"),
                    "{}: {error:#}",
                    case.input.name
                );
                assert!(!default_data_dir(&home).join("MANIFEST").exists());
            }
            case.check(confirmed);
        }
    }

    #[tokio::test]
    async fn a_set_aside_home_bootstraps_fresh() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join(BOOTSTRAP_CONSUMED_FILE_NAME), b"").unwrap();
        let aside = gents_service::repair::home::set_aside_home(&home)
            .await
            .unwrap();
        assert!(aside.join(BOOTSTRAP_CONSUMED_FILE_NAME).exists());
        initialize_disposable_home(&home, false).await.unwrap();
    }

    #[tokio::test]
    async fn provisioning_succeeds_after_a_home_was_archived() {
        use gents_store::local::home::{
            home_entries, retire_entries, RetireDisposition, RetireGroup,
        };
        let temp = tempfile::tempdir().unwrap();
        let temp = fs::canonicalize(temp.path()).unwrap();
        let home = temp.join("home");
        fs::create_dir_all(&home).unwrap();
        initialize_disposable_home(&home, false).await.unwrap();
        let owned = home_entries(&home, &[]).unwrap().owned;
        let backup = temp.join("backup");
        retire_entries(
            &[RetireGroup {
                name: "home",
                entries: &owned,
            }],
            RetireDisposition::Archive { backup: &backup },
        )
        .unwrap();
        let again = initialize_disposable_home(&home, false)
            .await
            .expect("a retired home reserves a fresh bootstrap again");
        assert_eq!(again["status"], "initialized");
        assert!(backup
            .join("home")
            .join(BOOTSTRAP_CONSUMED_FILE_NAME)
            .exists());
    }

    #[tokio::test]
    async fn an_initialized_home_reopens_without_ending_the_callers_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("retained"), "keep").unwrap();
        let first = initialize_disposable_home(&home, false).await.unwrap();
        let second = initialize_disposable_home(&home, false).await.unwrap();
        assert_eq!(first["status"], "initialized");
        assert_eq!(second["status"], "initialized");
        assert_eq!(second["node_did"], first["node_did"]);
        assert_eq!(second["default_agent_did"], first["default_agent_did"]);
        assert_eq!(fs::read_to_string(home.join("retained")).unwrap(), "keep");
    }

    #[tokio::test]
    async fn a_failed_initialization_releases_the_store_for_a_valid_retry() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("retained"), "keep").unwrap();
        let error = initialize_disposable_home(&home, true).await.unwrap_err();
        assert!(error.to_string().contains("--model-name must not be empty"));
        let retried = initialize_disposable_home(&home, false).await.unwrap();
        assert_eq!(retried["status"], "initialized");
        assert_eq!(fs::read_to_string(home.join("retained")).unwrap(), "keep");
    }

    fn refused_document_acp(
        error: &anyhow::Error,
    ) -> &gents_store::local::document_acp::DocumentAcpError {
        error
            .downcast_ref()
            .unwrap_or_else(|| panic!("not a document access refusal: {error:#}"))
    }

    fn unfinished_init(home: &Path, document_acp: gents_store::local::document_acp::DocumentAcp) {
        fs::create_dir_all(home).unwrap();
        write_init_config(
            home,
            &StoredInitConfig {
                home: home.to_string_lossy().into_owned(),
                node_name: "test-agent".into(),
                node_did: "did:key:unfinished".into(),
                key_path: None,
                identity_backend: None,
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: Some(ToolPackageArg::Readonly),
                tool_ceiling: tool_ceiling_for_package(ToolPackageArg::Readonly),
                tool_root: None,
                store_encryption: None,
                document_acp,
                client_identity: None,
                registry: None,
            },
        )
        .unwrap();
    }

    #[cfg(not(feature = "vera"))]
    fn refuses_an_embedded_vera_home(error: &anyhow::Error) -> bool {
        matches!(
            refused_document_acp(error),
            gents_store::local::document_acp::DocumentAcpError::Unavailable
        )
    }

    #[cfg(not(feature = "vera"))]
    #[tokio::test]
    async fn a_build_without_the_vera_node_refuses_an_embedded_vera_home_before_anything_is_written(
    ) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let mut args = init_args();
        args.home = Some(home.clone());
        args.document_acp = Some(DocumentAcpArg::Vera);
        let error = init_home(args).await.unwrap_err();
        assert!(refuses_an_embedded_vera_home(&error), "{error:#}");
        assert!(!home.exists());
    }

    #[tokio::test]
    async fn a_node_key_that_cannot_sign_for_vera_is_refused_before_anything_is_written() {
        use gents_store::local::document_acp::DocumentAcpError;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let mut args = init_args();
        args.home = Some(home.clone());
        args.document_acp = Some(DocumentAcpArg::Vera);
        args.identity_backend = IdentityBackendArg::MacosSecureEnclave;
        args.secure_enclave_label = Some("unused".into());
        let error = init_home(args).await.unwrap_err();
        assert!(matches!(
            refused_document_acp(&error),
            DocumentAcpError::Unavailable | DocumentAcpError::NodeKeyCannotSign { .. }
        ));
        assert!(!home.exists());
    }

    #[cfg(not(feature = "vera"))]
    #[tokio::test]
    async fn a_build_without_the_vera_node_refuses_a_rerun_on_a_home_that_recorded_embedded_vera() {
        use gents_store::local::document_acp::DocumentAcp;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        unfinished_init(&home, DocumentAcp::Vera);
        let mut args = init_args();
        args.home = Some(home.clone());
        let error = init_home(args).await.unwrap_err();
        assert!(refuses_an_embedded_vera_home(&error), "{error:#}");
        assert!(!default_data_dir(&home).exists());
    }

    #[tokio::test]
    async fn a_rerun_cannot_switch_the_choice_an_unfinished_init_recorded() {
        use gents_store::local::document_acp::{DocumentAcp, DocumentAcpError};
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        unfinished_init(&home, DocumentAcp::Local);
        let mut args = init_args();
        args.home = Some(home.clone());
        args.document_acp = Some(DocumentAcpArg::Vera);
        let error = init_home(args).await.unwrap_err();
        assert!(matches!(
            refused_document_acp(&error),
            DocumentAcpError::Switch {
                recorded: DocumentAcp::Local,
                requested: DocumentAcp::Vera,
            }
        ));
        assert!(!default_data_dir(&home).exists());
    }

    #[tokio::test]
    async fn sealed_bulletin_opt_in_resolves_only_embedded_vera_deployments() {
        use gents_store::local::document_acp::{DocumentAcp, VeraConnection};

        let mut args = init_args();
        args.vera_sealed_bulletin = true;
        args.vera_hybrid_transport = true;
        let client = "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76";
        assert!(validate_vera_init_args_preflight(&args, DocumentAcp::Local).is_err());
        assert!(matches!(
            resolve_vera_connection(&args, client).await.unwrap(),
            VeraConnection::Solo {
                sealed_bulletin: true,
                hybrid_transport: true,
            }
        ));

        args.vera_rpc_port = std::num::NonZeroU16::new(9845);
        args.vera_peer_port = std::num::NonZeroU16::new(9846);
        assert!(matches!(
            resolve_vera_connection(&args, client).await.unwrap(),
            VeraConnection::Host {
                peer_port: Some(peer),
                sealed_bulletin: true,
                hybrid_transport: true,
                ..
            } if peer.get() == 9846
        ));
        args.vera_peer_port = args.vera_rpc_port;
        assert!(resolve_vera_connection(&args, client).await.is_err());
        args.vera_peer_port = None;

        args.vera_anchor = Some("follower.json".into());
        assert!(validate_vera_init_args_preflight(&args, DocumentAcp::Vera).is_err());
        args.vera_anchor = None;
        args.vera_rpc_port = None;
        args.vera_rpc_urls = vec!["http://cluster:9845".into()];
        assert!(validate_vera_init_args_preflight(&args, DocumentAcp::Vera).is_err());
    }

    #[tokio::test]
    async fn embedded_backup_admission_supplies_the_peer_and_proof_route() -> anyhow::Result<()> {
        use gents_store::local::document_acp::{VeraConnection, CONSENSUS_KEY_BYTES};

        let directory = tempfile::tempdir()?;
        let anchor = directory.path().join("anchor.json");
        let admission = directory.path().join("admission.json");
        let account = "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76";
        std::fs::write(
            &anchor,
            serde_json::to_vec(&json!({
                "host_node": account,
                "group": "gents-device-home",
                "account": account,
                "deployment": 42,
                "consensus_key": "11".repeat(CONSENSUS_KEY_BYTES),
                "genesis_id": ([1_u8; 32]),
            }))?,
        )?;
        let registration = json!({"signatures": []});
        std::fs::write(
            &admission,
            serde_json::to_vec(&json!({
                "node_registration": registration,
                "embedded_backup": {
                    "record": [123, 125],
                    "active": "127.0.0.1:4421",
                    "listen": "127.0.0.1:0",
                    "peers": [],
                    "proof_rpc": "http://127.0.0.1:4422",
                    "device": ([2_u8; 32]),
                    "admission": 3,
                    "evidence": {},
                },
            }))?,
        )?;
        let mut args = init_args();
        args.vera_anchor = Some(anchor);
        args.vera_device_admission = Some(admission);
        args.vera_takeover_rpc_listen = Some("127.0.0.1:4423".parse()?);
        let connection = resolve_vera_connection(&args, account).await?;
        assert!(connection.is_follower());
        let VeraConnection::EmbeddedBackup {
            backup,
            device_registration,
            rpc_listen,
            ..
        } = connection
        else {
            anyhow::bail!("expected the admission to select a local backup");
        };
        assert_eq!(backup.active, "127.0.0.1:4421".parse()?);
        assert_eq!(backup.proof_rpc, "http://127.0.0.1:4422");
        assert_eq!(device_registration, registration);
        assert_eq!(rpc_listen, args.vera_takeover_rpc_listen);
        args.vera_takeover_rpc_listen = Some("0.0.0.0:4423".parse()?);
        assert!(resolve_vera_connection(&args, account).await.is_err());
        args.vera_takeover_rpc_listen = None;
        args.vera_rpc_port = std::num::NonZeroU16::new(1234);
        assert!(resolve_vera_connection(&args, account).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn external_vera_preflight_and_connection_resolution_validate_all_modes() {
        use gents_store::local::document_acp::{DocumentAcp, VeraConnection, VeraDeploymentAnchor};

        const VALID_KEY: &str = "92b050b6fbe80695b5d56835e978918e37c8707a7fad09a01ae782d4c3170c9baa4c2c196b36eac6b78ceb210b287aeb0727ef1c60e48042142f7bcc8b6382305cd50c5a4542c44ec72a4de6640c194f8ef36bea1dbed168ab6fd8681d910d55";
        const CLIENT_DID: &str = "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76";

        let temp = tempfile::tempdir().unwrap();
        let trust_path = temp.path().join("trust.json");
        fs::write(
            &trust_path,
            serde_json::to_vec(&json!({
                "chain_id": 42,
                "consensus_key": format!("0x{}", VALID_KEY.to_uppercase()),
            }))
            .unwrap(),
        )
        .unwrap();

        // --vera-rpc-url requires --document-acp vera.
        let mut local_args = init_args();
        local_args.vera_rpc_urls = vec!["http://minisforum-1:9845".to_owned()];
        local_args.vera_cluster_trust = Some(trust_path.clone());
        let err = validate_vera_init_args_preflight(&local_args, DocumentAcp::Local).unwrap_err();
        assert!(err.to_string().contains("--document-acp vera"), "{err:#}");

        // --vera-rpc-url requires either --vera-cluster-trust or --vera-anchor.
        let mut missing_mode = init_args();
        missing_mode.vera_rpc_urls = vec!["http://minisforum-1:9845".to_owned()];
        let err = validate_vera_init_args_preflight(&missing_mode, DocumentAcp::Vera).unwrap_err();
        assert!(err.to_string().contains("--vera-cluster-trust"), "{err:#}");

        // ExternalHost normalizes URLs (deduplicated) and consensus_key (lowercase, no 0x).
        let mut host_args = init_args();
        host_args.vera_rpc_urls = vec![
            "http://minisforum-1:9845".to_owned(),
            "http://minisforum-2:9845".to_owned(),
            "http://minisforum-1:9845".to_owned(),
        ];
        host_args.vera_cluster_trust = Some(trust_path.clone());
        validate_vera_init_args_preflight(&host_args, DocumentAcp::Vera).unwrap();
        let conn = resolve_vera_connection(&host_args, CLIENT_DID)
            .await
            .unwrap();
        assert_eq!(
            conn,
            VeraConnection::ExternalHost {
                rpc_urls: vec![
                    "http://minisforum-1:9845".to_owned(),
                    "http://minisforum-2:9845".to_owned(),
                ],
                account: identity::Did::new(CLIENT_DID).unwrap(),
                deployment: 42,
                consensus_key: VALID_KEY.to_owned(),
                finality_transition: None,
            }
        );

        // Malformed trust file (wrong key length) fails with an actionable error.
        let bad_trust = temp.path().join("bad-trust.json");
        fs::write(
            &bad_trust,
            serde_json::to_vec(&json!({
                "chain_id": 42,
                "consensus_key": "aa".repeat(32),
            }))
            .unwrap(),
        )
        .unwrap();
        let mut bad_host = init_args();
        bad_host.vera_rpc_urls = vec!["http://minisforum-1:9845".to_owned()];
        bad_host.vera_cluster_trust = Some(bad_trust);
        let err = resolve_vera_connection(&bad_host, CLIENT_DID)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("96 bytes"), "{err:#}");

        // ExternalFollower inherits rpc_urls from an ExternalHost anchor when --vera-rpc-url is omitted.
        let external_anchor_path = temp.path().join("external-anchor.json");
        let external_anchor = VeraDeploymentAnchor {
            host_node: "node-host".to_owned(),
            group: "group-1".to_owned(),
            account: identity::Did::new(CLIENT_DID).unwrap(),
            deployment: 42,
            consensus_key: VALID_KEY.to_owned(),
            genesis_id: [0x11; 32],
            finality_transition: None,
            rpc_urls: vec![
                "http://minisforum-1:9845".to_owned(),
                "http://minisforum-2:9845".to_owned(),
            ],
        };
        fs::write(
            &external_anchor_path,
            serde_json::to_vec(&external_anchor).unwrap(),
        )
        .unwrap();

        let mut inherit_follower = init_args();
        inherit_follower.vera_anchor = Some(external_anchor_path.clone());
        validate_vera_init_args_preflight(&inherit_follower, DocumentAcp::Vera).unwrap();
        let inherited = resolve_vera_connection(&inherit_follower, CLIENT_DID)
            .await
            .unwrap();
        assert_eq!(
            inherited,
            VeraConnection::ExternalFollower {
                rpc_urls: vec![
                    "http://minisforum-1:9845".to_owned(),
                    "http://minisforum-2:9845".to_owned(),
                ],
                anchor: external_anchor.clone(),
                device_registration: None,
            }
        );

        // Explicit --vera-rpc-url overrides anchor.rpc_urls for followers.
        let mut override_follower = inherit_follower;
        override_follower.vera_rpc_urls = vec!["http://workstation-2:9845".to_owned()];
        let overridden = resolve_vera_connection(&override_follower, CLIENT_DID)
            .await
            .unwrap();
        assert_eq!(
            overridden,
            VeraConnection::ExternalFollower {
                rpc_urls: vec!["http://workstation-2:9845".to_owned()],
                anchor: external_anchor,
                device_registration: None,
            }
        );

        // Anchor without rpc_urls and without --vera-rpc-port or --vera-rpc-url fails cleanly.
        let embedded_anchor_path = temp.path().join("embedded-anchor.json");
        let embedded_anchor = VeraDeploymentAnchor {
            host_node: "node-host".to_owned(),
            group: "group-1".to_owned(),
            account: identity::Did::new(CLIENT_DID).unwrap(),
            deployment: 42,
            consensus_key: VALID_KEY.to_owned(),
            genesis_id: [0x11; 32],
            finality_transition: None,
            rpc_urls: Vec::new(),
        };
        fs::write(
            &embedded_anchor_path,
            serde_json::to_vec(&embedded_anchor).unwrap(),
        )
        .unwrap();
        let mut missing_route = init_args();
        missing_route.vera_anchor = Some(embedded_anchor_path);
        let err = resolve_vera_connection(&missing_route, CLIENT_DID)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("--vera-rpc-port"), "{err:#}");
    }

    #[tokio::test]
    async fn dangerously_overwrite_preserves_existing_home_when_external_vera_input_is_invalid() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("retained"), "keep").unwrap();

        let mut args = init_args();
        args.home = Some(home.clone());
        args.dangerously_overwrite = true;
        args.document_acp = Some(DocumentAcpArg::Vera);
        args.vera_rpc_urls = vec!["http://minisforum-1:9845".to_owned()];
        args.vera_cluster_trust = Some(temp.path().join("missing-trust.json"));

        let err = init_home(args).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("reading Vera cluster trust")
                || format!("{err:#}").contains("cannot open"),
            "{err:#}"
        );
        assert_eq!(fs::read_to_string(home.join("retained")).unwrap(), "keep");
    }

    fn init_args() -> InitArgs {
        InitArgs {
            picked_connection: None,
            home: None,
            data_dir: None,
            dangerously_overwrite: false,
            reset: false,
            identity_only: false,
            node_name: "test-agent".to_string(),
            key_path: None,
            identity_backend: IdentityBackendArg::File,
            keychain_label: None,
            secure_enclave_label: None,
            store_key_custody: Some(gents_host::args::StoreKeyCustodyArg::File),
            document_acp: None,
            vera_sealed_bulletin: false,
            vera_hybrid_transport: false,
            vera_rpc_port: None,
            vera_peer_port: None,
            vera_rpc_urls: Vec::new(),
            vera_cluster_trust: None,
            vera_anchor: None,
            vera_device_admission: None,
            vera_takeover_rpc_listen: None,
            create_transport_group: false,
            inference_endpoint: None,
            backend_id: None,
            backend_name: None,
            backend_preset: None,
            provider_kind: None,
            openai_wire_api: None,
            api_key: None,
            api_key_env_var: None,
            model_name: Some("test-model".to_string()),
            max_concurrent: Some(2),
            max_queue_depth: 16,
            write_tools: false,
            yolo: false,
            tool_package: None,
            engineer: false,
            tool_root: None,
            disable_defra_query: false,
            enable_defra_query: false,
            defra_query_collections: Vec::new(),
            no_default_packs: true,
            registry: None,
            desktop_home: None,
        }
    }
}
