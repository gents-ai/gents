use super::{ClientRuntime, ClientRuntimeOptions};
use anyhow::Result;
use gents_desktop_core::client::journal::ClientJournal;
use gents_desktop_core::client::journal::JournalOptions;
use gents_observe::client_projection::observe::{spawn_observer, ObservedStores};
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::client_journal::runtime_directory::RuntimeDirectory;
use nuclei::sync::watch;
use std::sync::Arc;

impl ClientRuntime {
    pub async fn start() -> Result<Self> {
        Self::start_with_paths(DesktopPaths::platform_default()?).await
    }
    pub async fn start_with_paths(paths: DesktopPaths) -> Result<Self> {
        Self::start_with_paths_and_options(paths, ClientRuntimeOptions::default()).await
    }
    pub async fn start_with_paths_and_options(
        paths: DesktopPaths,
        options: ClientRuntimeOptions,
    ) -> Result<Self> {
        Self::start_reporting_stages(paths, options, None).await
    }
    pub async fn start_with_paths_reporting_stages(
        paths: DesktopPaths,
        options: ClientRuntimeOptions,
        completed_stage: watch::Sender<String>,
    ) -> Result<Self> {
        Self::start_reporting_stages(paths, options, Some(completed_stage)).await
    }
    async fn start_reporting_stages(
        paths: DesktopPaths,
        mut options: ClientRuntimeOptions,
        completed_stage: Option<watch::Sender<String>>,
    ) -> Result<Self> {
        use gents_store::identity::NodeIdentity as _;
        let edge = resolve_client_edge(&options)?;
        let inference_activity_client = net::http::Client::builder(edge.clone())
            .no_redirect()
            .build()
            .map_err(|error| anyhow::anyhow!("build inference activity client: {error}"))?;
        let journal = ClientJournal::open(
            paths.clone(),
            JournalOptions {
                store_key_custody: options.store_key_custody,
                store_key_provider: options.store_key_provider.take(),
            },
        )
        .await?;
        if let Some(stages) = &completed_stage {
            stages.send_replace("journal_ready".to_string());
        }
        let prepared = async {
            let directory = RuntimeDirectory::open(paths.runtime_directory_path()).await?;
            let stores = ObservedStores::new();
            let identity = journal.identity().clone();
            let runtime_endpoints = Arc::new(
                gents_store::config_client::runtime_endpoints::RuntimeEndpoints::new(
                    identity.client_signing_capability()?,
                ),
            );
            let observer =
                spawn_observer(stores.clone(), directory.clone(), runtime_endpoints.clone());
            Ok::<_, anyhow::Error>((directory, stores, identity, runtime_endpoints, observer))
        }
        .await;
        let (directory, stores, node_identity, runtime_endpoints, observer) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                journal.shutdown().await?;
                return Err(error);
            }
        };
        if let Some(stages) = completed_stage {
            stages.send_replace("runtime_observation_ready".to_string());
        }
        Ok(Self {
            owed: Default::default(),
            delivery_started: Default::default(),
            delivery_cancel: Default::default(),
            delivery_lock: Default::default(),
            access_requests: Default::default(),
            edge,
            journal,
            paths,
            options,
            node_identity,
            runtime_endpoints,
            inference_activity_client,
            directory,
            stores,
            observer: nuclei::sync::Mutex::new(Some(observer)),
            inference_observation_epoch: Default::default(),
            inference_observations: Default::default(),
            request_patch_signatures: Default::default(),
            context_details: Default::default(),
            starters: Default::default(),
            unreadable_questions: Default::default(),
            shutdown_completion: Default::default(),
            last_mutation_error: Default::default(),
        })
    }
}

fn resolve_client_edge(options: &ClientRuntimeOptions) -> Result<edge::Edge> {
    if let Some(edge) = &options.edge {
        return Ok(edge.clone());
    }
    if let Ok(edge) = gents_protocol::graphql::process_edge() {
        return Ok(edge);
    }
    #[cfg(feature = "tauri-host")]
    {
        Ok(crate::runtime_setup::desktop_edge().clone())
    }
    #[cfg(not(feature = "tauri-host"))]
    {
        anyhow::bail!("ClientRuntime requires an Edge")
    }
}

pub(super) fn normalize_required<'a>(field: &str, value: &'a str) -> Result<&'a str> {
    let value = value.trim();
    anyhow::ensure!(!value.is_empty(), "{field} is required");
    Ok(value)
}
