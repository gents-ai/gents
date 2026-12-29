use rapidhash::{HashSetExt, RapidHashMap, RapidHashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;

use gents_documents::inference_backend::UNKNOWN_PROBE_STATUS;
use gents_documents::InferenceBackend;

use super::oauth::{oauth_credential_for_probe, OAuthProbeContext};
use super::{
    bounded_probe_error, probe_configuration_fingerprint, probe_event, step_backend,
    AdmittedCallProgress, BackendHealthEntry, BackendHealthMap, BackendHealthSnapshot,
    BackendProberOptions, ProbeEvent, ProbeOutcome,
};

/// Upper bound on periodic re-probe backoff for backends awaiting account
/// recovery (`credentials_required` / `subscription_not_entitled`). A
/// credential or configuration change still probes immediately.
const MAX_RECOVERY_BACKOFF: Duration = Duration::from_secs(3600);

pub(super) fn recovery_backoff_interval(base_interval: Duration, failure_count: u32) -> Duration {
    let shift = failure_count.saturating_sub(1).min(6);
    let multiplier = 1u32 << shift;
    base_interval
        .saturating_mul(5)
        .saturating_mul(multiplier)
        .min(MAX_RECOVERY_BACKOFF)
}

#[derive(Debug, Default)]
pub struct ProbeCycleOutcome {
    pub flipped: Vec<String>,
    pub promotable: Vec<String>,
    pub(crate) completed: bool,
}

#[derive(Default)]
pub(super) struct ProbeSchedule {
    pub(super) known: RapidHashMap<String, InferenceBackend>,
}

impl ProbeSchedule {
    /// Lean `Proofs.BackendHealth.shouldProbeWithRecovery`.
    pub(super) fn should_probe_with_recovery(
        known_present: bool,
        enabled: bool,
        periodic: bool,
        needs_recovery: bool,
        credentials_changed: bool,
        recovery_backoff_due: bool,
    ) -> bool {
        enabled
            && (!known_present
                || credentials_changed
                || (periodic && (!needs_recovery || recovery_backoff_due)))
    }

    pub(super) fn select_for_cycle(
        &mut self,
        backends: &[InferenceBackend],
        periodic: bool,
        changed_oauth_providers: &RapidHashSet<String>,
        health: &RapidHashMap<String, BackendHealthSnapshot>,
        now: DateTime<Utc>,
        base_interval: Duration,
    ) -> RapidHashSet<String> {
        use crate::backends::provider::BackendProviderOauthExt;
        let due = backends
            .iter()
            .filter(|backend| {
                let known_present = self
                    .known
                    .get(&backend.backend_id)
                    .is_some_and(|previous| same_probe_inputs(previous, backend));
                let measured = health.get(&backend.backend_id);
                let needs_recovery =
                    measured.is_some_and(|entry| entry.state.needs_account_recovery());
                let recovery_backoff_due = measured.is_none_or(|entry| {
                    let backoff = recovery_backoff_interval(base_interval, entry.failure_count);
                    now.signed_duration_since(entry.last_probe_at)
                        .to_std()
                        .is_ok_and(|elapsed| elapsed >= backoff)
                });
                let backend_credentials_changed = backend.auth.uses_node_oauth()
                    && backend
                        .provider_kind
                        .oauth_provider()
                        .is_some_and(|provider| changed_oauth_providers.contains(provider));
                Self::should_probe_with_recovery(
                    known_present,
                    backend.enabled,
                    periodic,
                    needs_recovery,
                    backend_credentials_changed,
                    recovery_backoff_due,
                )
            })
            .map(|backend| backend.backend_id.clone())
            .collect();
        self.known = backends
            .iter()
            .filter(|backend| backend.enabled)
            .map(|backend| (backend.backend_id.clone(), backend.clone()))
            .collect();
        due
    }
}

fn same_probe_inputs(previous: &InferenceBackend, current: &InferenceBackend) -> bool {
    previous.provider_kind == current.provider_kind
        && previous.openai_wire_api == current.openai_wire_api
        && previous.endpoint == current.endpoint
        && previous.auth == current.auth
        && previous.client_version == current.client_version
        && previous.connect_timeout_secs == current.connect_timeout_secs
        && previous.discovery_timeout_secs == current.discovery_timeout_secs
}

/// The probe's deadline: the backend's discovery timeout, never beyond the
/// prober's own. It is the probe's only timeout, so a probe that runs out of
/// time ends as a timeout rather than as a transport error.
pub(super) fn probe_timeout(
    backend: &InferenceBackend,
    options: &BackendProberOptions,
) -> Duration {
    Duration::from_secs(backend.effective_discovery_timeout_secs().max(1) as u64)
        .min(options.probe_timeout)
}

enum Probed {
    Answered(Vec<gents_documents::AdvertisedModel>),
    Failed(anyhow::Error),
    TimedOut { admitted_call_progressed: bool },
}

impl Probed {
    fn outcome(&self) -> (ProbeOutcome, bool) {
        match self {
            Self::Answered(_) => (ProbeOutcome::Answered, false),
            Self::Failed(_) => (ProbeOutcome::Failed, false),
            Self::TimedOut {
                admitted_call_progressed,
            } => (ProbeOutcome::TimedOut, *admitted_call_progressed),
        }
    }
}

/// One models-endpoint probe under its deadline; `None` once shutdown cancels
/// it. A timeout reports whether a call admitted to the backend received a
/// response item while the probe ran.
async fn probe_models<F>(
    env: ProbeEnv<'_>,
    backend: &InferenceBackend,
    discover: F,
) -> Option<Probed>
where
    F: std::future::Future<Output = anyhow::Result<Vec<gents_documents::AdvertisedModel>>>,
{
    let mark = env
        .progress
        .map(|progress| (progress, progress.progress_mark(&backend.backend_id)));
    let cancellation = env.cancel.cloned().unwrap_or_default();
    let result = cancellation
        .run_until_cancelled(nuclei::time::timeout(
            probe_timeout(backend, env.options),
            discover,
        ))
        .await?;
    if cancellation.is_cancelled() {
        return None;
    }
    Some(match result {
        Ok(Ok(models)) => Probed::Answered(models),
        Ok(Err(error)) => Probed::Failed(error),
        Err(_) => Probed::TimedOut {
            admitted_call_progressed: mark
                .is_some_and(|(progress, mark)| progress.progress_mark(&backend.backend_id) > mark),
        },
    })
}

async fn record_discovered_catalog(
    node: &Arc<EmbeddedNode>,
    backend: &InferenceBackend,
    doc: &str,
    node_did: Option<&str>,
    models: Vec<gents_documents::AdvertisedModel>,
) {
    let catalog = gents_documents::BackendModelCatalog {
        node_did: node_did.map(str::to_string),
        observed_at: Utc::now().to_rfc3339(),
        models,
    };
    if let Err(error) =
        crate::backends::registry::record_model_catalog_for_document(node, backend, doc, catalog)
            .await
    {
        tracing::warn!(
            node_did = %backend.node_did,
            backend_id = %backend.backend_id,
            credential_scope = node_did.unwrap_or("shared"),
            error = %error,
            "backend probe: discovered models but could not record the catalog; \
             previous observation preserved"
        );
    }
}

pub async fn probe_backends_cycle(
    node: &Arc<EmbeddedNode>,
    client: &net::http::Client,
    backends: &[InferenceBackend],
    now: DateTime<Utc>,
    health_map: &BackendHealthMap,
    options: &BackendProberOptions,
    oauth: Option<OAuthProbeContext<'_>>,
) -> ProbeCycleOutcome {
    let env = ProbeEnv {
        now,
        health_map,
        options,
        cancel: None,
        progress: None,
    };
    probe_selected_backends(node, client, backends, env, oauth, None).await
}

#[derive(Clone, Copy)]
pub(super) struct ProbeEnv<'a> {
    pub(super) now: DateTime<Utc>,
    pub(super) health_map: &'a BackendHealthMap,
    pub(super) options: &'a BackendProberOptions,
    pub(super) cancel: Option<&'a CancellationToken>,
    pub(super) progress: Option<&'a dyn AdmittedCallProgress>,
}

/// Shutdown cancels remote observation, never an admitted catalog write. An
/// interrupted observation supplies no health event or complete probe-cycle view.
pub(super) async fn probe_selected_backends(
    node: &Arc<EmbeddedNode>,
    client: &net::http::Client,
    backends: &[InferenceBackend],
    env: ProbeEnv<'_>,
    oauth: Option<OAuthProbeContext<'_>>,
    selected: Option<&RapidHashSet<String>>,
) -> ProbeCycleOutcome {
    let ProbeEnv { health_map, .. } = env;
    let mut outcome = ProbeCycleOutcome::default();
    let mut probed_ids = RapidHashSet::new();

    for backend in backends {
        if env.cancel.is_some_and(CancellationToken::is_cancelled) {
            return outcome;
        }
        if backend.auth.uses_node_oauth() && oauth.is_none() {
            continue;
        }
        probed_ids.insert(backend.backend_id.clone());
        if selected.is_some_and(|due| !due.contains(&backend.backend_id)) {
            continue;
        }
        let Ok(doc) = crate::backends::registry::capture_backend_document(node, backend).await
        else {
            continue;
        };
        if backend.auth.uses_node_oauth() {
            let Some(context) = oauth.as_ref() else {
                continue;
            };
            let credential = oauth_credential_for_probe(context, backend).await;
            if env.cancel.is_some_and(CancellationToken::is_cancelled) {
                return outcome;
            }
            let (event, error_text, credential_id) = match credential {
                Ok(credential) => {
                    let credential_id = Some(credential.credential_id.clone());
                    let Some(probed) = probe_models(
                        env,
                        backend,
                        crate::backends::provider::discover_models(
                            client,
                            backend.provider_kind,
                            &backend.endpoint,
                            None,
                            Some(&credential),
                            backend.client_version.as_deref(),
                        ),
                    )
                    .await
                    else {
                        return outcome;
                    };
                    let (probe, progressed) = probed.outcome();
                    let error_text = match probed {
                        Probed::Answered(models) => {
                            record_discovered_catalog(
                                &context.node,
                                backend,
                                &doc,
                                Some(context.node_did),
                                models,
                            )
                            .await;
                            None
                        }
                        Probed::Failed(error) => Some(error.to_string()),
                        Probed::TimedOut { .. } => Some("probe timed out".to_string()),
                    };
                    (probe_event(probe, progressed), error_text, credential_id)
                }
                Err(error) => {
                    use crate::auth::credential::{OAuthAuthProblem, OAuthCredentialError};
                    let credential_id = error.credential_id.clone();
                    let event = match &error.source {
                        OAuthCredentialError::Auth(auth) => match &auth.problem {
                            OAuthAuthProblem::Missing
                            | OAuthAuthProblem::WrongMode { .. }
                            | OAuthAuthProblem::Expired => ProbeEvent::CredentialsRejected,
                            OAuthAuthProblem::NotEntitled => ProbeEvent::SubscriptionNotEntitled,
                            OAuthAuthProblem::Other(_) => ProbeEvent::ProbeFail,
                        },
                        OAuthCredentialError::Other(_) => ProbeEvent::ProbeFail,
                    };
                    (Some(event), Some(format!("{error:#}")), credential_id)
                }
            };
            record_probe_result(
                node,
                backend,
                event,
                error_text,
                credential_id,
                env,
                &mut outcome,
            )
            .await;
            continue;
        }

        let resolved_auth = crate::auth::credential::resolve_runtime_backend_auth(
            node,
            &backend.node_did,
            backend.provider_kind,
            &backend.endpoint,
            &backend.auth,
        )
        .await;
        let private_client = if matches!(
            &backend.auth,
            gents_documents::BackendAuth::Credential { .. }
        ) {
            match gents_protocol::graphql::http_client_builder()
                .and_then(|builder| builder.no_redirect().build())
            {
                Ok(client) => Some(client),
                Err(error) => {
                    record_probe_event(
                        node,
                        backend,
                        ProbeEvent::ProbeFail,
                        Some(error.to_string()),
                        None,
                        env,
                        &mut outcome,
                    )
                    .await;
                    continue;
                }
            }
        } else {
            None
        };
        let client = private_client.as_ref().unwrap_or(client);
        let (event, error_text) = match resolved_auth.and_then(|auth| auth.probe_key()) {
            Err(error) => (Some(ProbeEvent::ProbeFail), Some(error.to_string())),
            Ok(api_key) => {
                let Some(probed) = probe_models(
                    env,
                    backend,
                    crate::backends::provider::discover_models(
                        client,
                        backend.provider_kind,
                        &backend.endpoint,
                        api_key.as_deref(),
                        None,
                        backend.client_version.as_deref(),
                    ),
                )
                .await
                else {
                    return outcome;
                };
                let (probe, progressed) = probed.outcome();
                let error_text = match probed {
                    Probed::Answered(models) => {
                        record_discovered_catalog(node, backend, &doc, None, models).await;
                        None
                    }
                    Probed::Failed(error) => Some(
                        if matches!(
                            &backend.auth,
                            gents_documents::BackendAuth::Credential { .. }
                        ) {
                            "backend discovery failed".to_owned()
                        } else {
                            error.to_string()
                        },
                    ),
                    Probed::TimedOut { .. } => Some("probe timed out".to_string()),
                };
                (probe_event(probe, progressed), error_text)
            }
        };

        record_probe_result(node, backend, event, error_text, None, env, &mut outcome).await;
    }

    if env.cancel.is_none_or(|cancel| !cancel.is_cancelled()) {
        health_map.retain_backends(&probed_ids).await;
    }
    outcome
}

/// Records the event a probe supplied; a probe that supplied none (its models
/// endpoint timed out while an admitted call received responses) leaves the
/// backend's measurement as it was.
async fn record_probe_result(
    node: &Arc<EmbeddedNode>,
    backend: &InferenceBackend,
    event: Option<ProbeEvent>,
    error_text: Option<String>,
    credential_id: Option<String>,
    env: ProbeEnv<'_>,
    outcome: &mut ProbeCycleOutcome,
) {
    match event {
        Some(event) => {
            record_probe_event(
                node,
                backend,
                event,
                error_text,
                credential_id,
                env,
                outcome,
            )
            .await
        }
        None => tracing::info!(
            backend_id = %backend.backend_id,
            endpoint = %backend.endpoint,
            "backend probe: models endpoint timed out while an admitted call received responses; \
             health unchanged"
        ),
    }
}

pub(super) async fn record_probe_event(
    node: &Arc<EmbeddedNode>,
    backend: &InferenceBackend,
    event: ProbeEvent,
    error_text: Option<String>,
    credential_id: Option<String>,
    env: ProbeEnv<'_>,
    outcome: &mut ProbeCycleOutcome,
) {
    let ProbeEnv {
        now,
        health_map,
        options,
        ..
    } = env;
    let error_text = error_text.map(bounded_probe_error);
    let fingerprint = probe_configuration_fingerprint(backend);
    let (previous, observed_state) = health_map
        .get_model(
            &backend.backend_id,
            &fingerprint,
            options.failure_threshold_k,
        )
        .await;
    let next = step_backend(previous, event, options.failure_threshold_k);
    let veto_flipped = observed_state.blocks_routing() != next.0.blocks_routing();

    if veto_flipped || observed_state.readiness_reason() != next.0.readiness_reason() {
        tracing::warn!(
            backend_id = %backend.backend_id,
            endpoint = %backend.endpoint,
            previous_state = %observed_state.as_str(),
            next_state = %next.0.as_str(),
            failure_count = next.1,
            error = error_text.as_deref().unwrap_or(""),
            "backend probe: routing availability or account recovery changed"
        );
        outcome.flipped.push(backend.backend_id.clone());
    } else if event == ProbeEvent::ProbeFail {
        tracing::debug!(
            backend_id = %backend.backend_id,
            endpoint = %backend.endpoint,
            state = %next.0.as_str(),
            failure_count = next.1,
            error = error_text.as_deref().unwrap_or(""),
            "backend probe failed"
        );
    }

    if event == ProbeEvent::ProbeSuccess {
        match crate::backends::registry::lookup_backend_observation_for_runtime(
            node,
            &backend.node_did,
            &backend.backend_id,
        )
        .await
        {
            Ok(Some(observation))
                if observation
                    .probe_status
                    .as_deref()
                    .unwrap_or(UNKNOWN_PROBE_STATUS)
                    == UNKNOWN_PROBE_STATUS =>
            {
                outcome.promotable.push(backend.backend_id.clone());
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(node_did = %backend.node_did,
                backend_id = %backend.backend_id, %error,
                "backend probe: could not read promotion observation"),
        }
    }

    health_map
        .set_entry(
            backend.backend_id.clone(),
            BackendHealthEntry {
                state: next.0,
                failure_count: next.1,
                last_probe_at: now,
                last_error: error_text,
                configuration_fingerprint: Some(fingerprint),
                credential_id,
            },
        )
        .await;
}
