use std::sync::Arc;

use chrono::Utc;
use defra_node::Node as EmbeddedNode;
use nuclei::sync::mpsc;
use nuclei::sync::CancellationToken;

use crate::backends::registry::{
    capture_backend_document, list_enabled_backends_for_runtime,
    set_backend_probe_status_for_connection,
};

use super::oauth::OAuthProbeContext;
use super::probe::{probe_selected_backends, ProbeCycleOutcome, ProbeEnv, ProbeSchedule};
use super::{AdmittedCallProgress, BackendHealthMap, BackendProberOptions};

/// What a scheduled cycle runs under: the schedule choosing the backends due
/// (with whether the interval fired), shutdown, and the progress of the calls
/// admitted to each backend.
#[derive(Default)]
pub(super) struct CycleControl<'a> {
    pub(super) schedule: Option<(&'a mut ProbeSchedule, bool)>,
    pub(super) credentials_changed: bool,
    pub(super) cancel: Option<&'a CancellationToken>,
    pub(super) progress: Option<&'a dyn AdmittedCallProgress>,
}

pub async fn run_backend_probe_cycle(
    node: Arc<EmbeddedNode>,
    client: &net::http::Client,
    health_map: &BackendHealthMap,
    options: &BackendProberOptions,
    node_did: &str,
) -> ProbeCycleOutcome {
    run_scheduled_backend_probe_cycle(
        node,
        client,
        health_map,
        options,
        node_did,
        CycleControl::default(),
    )
    .await
}

pub(super) async fn run_scheduled_backend_probe_cycle(
    node: Arc<EmbeddedNode>,
    client: &net::http::Client,
    health_map: &BackendHealthMap,
    options: &BackendProberOptions,
    node_did: &str,
    control: CycleControl<'_>,
) -> ProbeCycleOutcome {
    let CycleControl {
        schedule,
        credentials_changed,
        cancel,
        progress,
    } = control;
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return ProbeCycleOutcome::default();
    }
    let backends = match list_enabled_backends_for_runtime(&node, node_did).await {
        Ok(backends) => backends,
        Err(error) => {
            tracing::warn!(error = %error, "backend probe: could not list backends");
            return ProbeCycleOutcome::default();
        }
    };

    let mut documents = std::collections::BTreeMap::new();
    for backend in &backends {
        if let Ok(doc) = capture_backend_document(&node, backend).await {
            documents.insert(backend.backend_id.clone(), doc);
        }
    }
    let now = Utc::now();
    let selected = match schedule {
        Some((schedule, periodic)) => {
            let health_snapshot = health_map.snapshot().await;
            Some(schedule.select_for_cycle(
                &backends,
                periodic,
                credentials_changed,
                &health_snapshot,
                now,
                options.probe_interval,
            ))
        }
        None => None,
    };
    let outcome = probe_selected_backends(
        &node,
        client,
        &backends,
        ProbeEnv {
            now,
            health_map,
            options,
            cancel,
            progress,
        },
        Some(OAuthProbeContext {
            node: node.clone(),
            node_did,
        }),
        selected.as_ref(),
    )
    .await;

    for backend in backends.iter().filter(|backend| {
        outcome
            .promotable
            .iter()
            .any(|backend_id| backend_id == &backend.backend_id)
    }) {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            break;
        }
        let Some(doc) = documents.get(&backend.backend_id) else {
            continue;
        };
        match set_backend_probe_status_for_connection(&node, backend, doc, "healthy", now).await {
            Ok(()) => tracing::info!(
                node_did = %backend.node_did,
                backend_id = %backend.backend_id,
                "backend probe: promoted shared document unknown -> healthy"
            ),
            Err(error) => tracing::warn!(
                node_did = %backend.node_did,
                backend_id = %backend.backend_id,
                error = %error,
                "backend probe: reachable but failed to persist promotion"
            ),
        }
    }

    outcome
}

pub fn spawn_backend_prober(
    node: Arc<EmbeddedNode>,
    health_map: BackendHealthMap,
    options: BackendProberOptions,
    health_events_tx: mpsc::Sender<()>,
    cancel: CancellationToken,
    node_did: String,
    progress: Arc<dyn AdmittedCallProgress>,
) -> nuclei::Task<()> {
    let backend_collection =
        gents_store::subscription_source::collection_ids(&node, ["InferenceBackendMetadata"])
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "backend prober: probing on the interval only");
                Vec::new()
            });
    let credential_collection =
        gents_store::subscription_source::collection_ids(&node, ["OAuthCredential"])
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "backend prober: credential wake subscription unavailable");
                Vec::new()
            });
    let mut changes = gents_store::subscription_source::subscribe(&node, backend_collection);
    let mut credential_changes =
        gents_store::subscription_source::subscribe(&node, credential_collection);
    nuclei::spawn(async move {
        let client = match gents_protocol::graphql::http_client_builder()
            .and_then(|builder| builder.no_redirect().build())
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(error = %error, "backend prober: could not build HTTP client");
                return;
            }
        };

        let mut ticker = nuclei::time::interval(options.probe_interval);
        ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
        let mut schedule = ProbeSchedule::default();

        loop {
            let (periodic, credentials_changed) = nuclei::select! {
                biased;
                _ = cancel.cancelled() => {
                    tracing::debug!("backend prober cancelled");
                    return;
                }
                _ = ticker.tick() => (true, false),
                batch = changes.recv() => {
                    if batch.is_none() {
                        return;
                    }
                    (false, false)
                }
                batch = credential_changes.recv() => {
                    if batch.is_none() {
                        return;
                    }
                    (false, true)
                }
            };
            let outcome = run_scheduled_backend_probe_cycle(
                node.clone(),
                &client,
                &health_map,
                &options,
                &node_did,
                CycleControl {
                    schedule: Some((&mut schedule, periodic)),
                    credentials_changed,
                    cancel: Some(&cancel),
                    progress: Some(progress.as_ref()),
                },
            )
            .await;
            if !outcome.flipped.is_empty() {
                let _ = health_events_tx.try_send(());
            }
        }
    })
}
