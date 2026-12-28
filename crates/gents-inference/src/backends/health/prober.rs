use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::mpsc;
use nuclei::sync::CancellationToken;
use rapidhash::{RapidHashMap, RapidHashSet};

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
    pub(super) changed_oauth_providers: RapidHashSet<String>,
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
        changed_oauth_providers,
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

    let mut documents = BTreeMap::new();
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
                &changed_oauth_providers,
                &health_snapshot,
                now,
                options.probe_interval,
            ))
        }
        None => None,
    };
    let mut outcome = probe_selected_backends(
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

    outcome.completed = cancel.is_none_or(|token| !token.is_cancelled());
    outcome
}

type ProviderCredentialFingerprint = Vec<(String, bool, DateTime<Utc>, Option<DateTime<Utc>>)>;

async fn snapshot_oauth_credentials(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
) -> Option<RapidHashMap<String, ProviderCredentialFingerprint>> {
    let access = crate::auth::credential::runtime_credential_access(node, node_did).ok()?;
    let accounts = crate::auth::credential::list_stored_accounts(&access, node_did)
        .await
        .ok()?;
    let mut grouped = RapidHashMap::<String, ProviderCredentialFingerprint>::default();
    for account in accounts {
        grouped.entry(account.provider).or_default().push((
            account.credential_id,
            account.enabled,
            account.access_token_expires_at,
            account.last_refresh,
        ));
    }
    for rows in grouped.values_mut() {
        rows.sort();
    }
    Some(grouped)
}

fn diff_changed_oauth_providers(
    previous: &RapidHashMap<String, ProviderCredentialFingerprint>,
    current: &RapidHashMap<String, ProviderCredentialFingerprint>,
) -> RapidHashSet<String> {
    let mut changed = RapidHashSet::default();
    for (provider, rows) in current {
        if previous.get(provider) != Some(rows) {
            changed.insert(provider.clone());
        }
    }
    for provider in previous.keys() {
        if !current.contains_key(provider) {
            changed.insert(provider.clone());
        }
    }
    changed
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
        let mut oauth_snapshot = snapshot_oauth_credentials(&node, &node_did)
            .await
            .unwrap_or_default();

        loop {
            let (periodic, changed_oauth_providers, next_oauth_snapshot) = nuclei::select! {
                biased;
                _ = cancel.cancelled() => {
                    tracing::debug!("backend prober cancelled");
                    return;
                }
                _ = ticker.tick() => {
                    let (changed, next_snapshot) =
                        match snapshot_oauth_credentials(&node, &node_did).await {
                            Some(current) => {
                                let diff = diff_changed_oauth_providers(&oauth_snapshot, &current);
                                (diff, Some(current))
                            }
                            None => (RapidHashSet::default(), None),
                        };
                    (true, changed, next_snapshot)
                }
                batch = changes.recv() => {
                    if batch.is_none() {
                        return;
                    }
                    (false, RapidHashSet::default(), None)
                }
                batch = credential_changes.recv() => {
                    let Some(batch) = batch else {
                        return;
                    };
                    // Ignore empty batches that do not ask for a resync; real
                    // credential changes (including resync_required AccessWakes)
                    // are filtered by diff_changed_oauth_providers so ambient
                    // ACP churn never bypasses recovery backoff.
                    if !batch.resync_required && batch.updates == 0 && batch.changes.is_empty() {
                        continue;
                    }
                    let (changed, next_snapshot) =
                        match snapshot_oauth_credentials(&node, &node_did).await {
                            Some(current) => {
                                let diff = diff_changed_oauth_providers(&oauth_snapshot, &current);
                                (diff, Some(current))
                            }
                            None => continue,
                        };
                    if changed.is_empty() {
                        continue;
                    }
                    (false, changed, next_snapshot)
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
                    changed_oauth_providers,
                    cancel: Some(&cancel),
                    progress: Some(progress.as_ref()),
                },
            )
            .await;
            if outcome.completed {
                if let Some(next_snapshot) = next_oauth_snapshot {
                    oauth_snapshot = next_snapshot;
                }
            }
            if !outcome.flipped.is_empty() {
                let _ = health_events_tx.try_send(());
            }
        }
    })
}
