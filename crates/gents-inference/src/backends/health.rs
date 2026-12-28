//! Scheduled inference-backend prober.
//!
//! Measured reachability is deliberately NOT persisted to the fleet-replicated
//! `InferenceBackend` document: the shared document's `probe_status` stays the
//! operator/bootstrap intent knob, and the prober's only doc write is the
//! recurring `unknown → healthy` promotion.

use rapidhash::{RapidHashMap, RapidHashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use nuclei::sync::{watch, RwLock};

use gents_documents::InferenceBackend;

#[cfg(feature = "embedded-node")]
pub(crate) mod oauth;
#[cfg(feature = "embedded-node")]
mod probe;
#[cfg(feature = "embedded-node")]
mod prober;
#[cfg(all(test, feature = "embedded-node"))]
mod tests;

#[cfg(feature = "embedded-node")]
pub use oauth::OAuthProbeContext;
#[cfg(feature = "embedded-node")]
pub use probe::{probe_backends_cycle, ProbeCycleOutcome};
#[cfg(feature = "embedded-node")]
pub use prober::{run_backend_probe_cycle, spawn_backend_prober};

const PROBE_CONFIG_FINGERPRINT_TAG: &str = "gents-backend-probe-config-v1";
const PROBE_CONFIG_FINGERPRINT_PREFIX: &str = "sha256:probe-v1:";

/// Cross-process deterministic, secret-free fingerprint of the connection and
/// discovery fields that affect a backend's probe result. Inline credential
/// values are omitted so public status reports never expose or enable testing
/// raw secrets.
pub fn probe_configuration_fingerprint(backend: &InferenceBackend) -> String {
    use gents_documents::BackendAuth;
    use sha2::{Digest, Sha256};

    let fields = crate::backends::registry::backend_fields(backend);
    let auth_summary = match &fields.backend_auth {
        BackendAuth::Unauthenticated => ("unauthenticated", "", ""),
        BackendAuth::Credential { id, version } => ("credential", id.as_str(), version.as_str()),
        BackendAuth::Environment { variable } => ("environment", variable.as_str(), ""),
        BackendAuth::NodeOAuth { account_ref } => {
            ("node_oauth", account_ref.as_deref().unwrap_or(""), "")
        }
        BackendAuth::NodeOAuthPool { allow_overage } => (
            "node_oauth_pool",
            if *allow_overage { "true" } else { "false" },
            "",
        ),
        BackendAuth::ApiKey { .. } => ("inline_api_key", "", ""),
        BackendAuth::AwsCredentials { .. } => ("inline_aws_credentials", "", ""),
        BackendAuth::GoogleCredentials { .. } => ("inline_google_credentials", "", ""),
    };
    let encoded = serde_json::to_vec(&(
        PROBE_CONFIG_FINGERPRINT_TAG,
        &fields.backend_id,
        &fields.backend_provider_kind,
        &fields.openai_wire_api,
        &fields.backend_endpoint,
        auth_summary,
        &fields.claude_platform,
        &fields.client_version,
        backend.connect_timeout_secs,
        backend.discovery_timeout_secs,
    ))
    .expect("probe configuration fields serialize");
    let digest = Sha256::digest(&encoded);
    let mut out = String::with_capacity(PROBE_CONFIG_FINGERPRINT_PREFIX.len() + 64);
    out.push_str(PROBE_CONFIG_FINGERPRINT_PREFIX);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Whether a JSON runtime probe report from `/status` matches `backend`'s
/// current connection and discovery configuration. Reports without a
/// `configuration_fingerprint` field remain accepted for compatibility with
/// synthetic fixtures and older runtimes.
pub fn probe_matches_backend(backend: &InferenceBackend, probe: &serde_json::Value) -> bool {
    probe
        .get("configuration_fingerprint")
        .and_then(serde_json::Value::as_str)
        .is_none_or(|measured| measured == probe_configuration_fingerprint(backend))
}

/// Node-local health observation settings, independent of an agent's
/// inference execution and provider retry policy.
#[derive(Clone, Debug)]
pub struct BackendProberOptions {
    pub probe_interval: Duration,
    pub probe_timeout: Duration,
    pub failure_threshold_k: u32,
}

impl Default for BackendProberOptions {
    fn default() -> Self {
        Self {
            probe_interval: Duration::from_secs(60),
            probe_timeout: Duration::from_secs(10),
            failure_threshold_k: 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendHealthState {
    Unknown,
    Healthy,
    Degraded,
    Unhealthy,
    CredentialsRequired,
    SubscriptionNotEntitled,
}

impl BackendHealthState {
    pub fn blocks_routing(self) -> bool {
        matches!(
            self,
            Self::Unhealthy | Self::CredentialsRequired | Self::SubscriptionNotEntitled
        )
    }

    pub fn needs_account_recovery(self) -> bool {
        matches!(
            self,
            Self::CredentialsRequired | Self::SubscriptionNotEntitled
        )
    }

    pub fn readiness_reason(
        self,
    ) -> Option<gents_protocol::node_readiness::AgentReadinessUnavailableReason> {
        use gents_protocol::node_readiness::AgentReadinessUnavailableReason as Reason;
        match self {
            Self::CredentialsRequired => Some(Reason::CredentialsRequired),
            Self::SubscriptionNotEntitled => Some(Reason::SubscriptionNotEntitled),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unhealthy => "unhealthy",
            Self::CredentialsRequired => "credentials_required",
            Self::SubscriptionNotEntitled => "subscription_not_entitled",
        }
    }
}

/// Evidence the prober reads from the owner of the calls admitted to a
/// backend: a mark that grows whenever one of those calls receives a response
/// item, so a mark that grew while a probe ran shows the backend serving.
pub trait AdmittedCallProgress: Send + Sync {
    fn progress_mark(&self, backend_id: &str) -> u64;
}

/// How one models-endpoint probe ended (Lean `Proofs.BackendHealth.ProbeOutcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    Answered,
    Failed,
    TimedOut,
}

/// Lean `Proofs.BackendHealth.probeEvent`.
pub(crate) fn probe_event(
    outcome: ProbeOutcome,
    admitted_call_progressed: bool,
) -> Option<ProbeEvent> {
    match outcome {
        ProbeOutcome::Answered => Some(ProbeEvent::ProbeSuccess),
        ProbeOutcome::Failed => Some(ProbeEvent::ProbeFail),
        ProbeOutcome::TimedOut if admitted_call_progressed => None,
        ProbeOutcome::TimedOut => Some(ProbeEvent::ProbeFail),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProbeEvent {
    ProbeSuccess,
    ProbeFail,
    CredentialsRejected,
    SubscriptionNotEntitled,
    ConfigurationChanged,
}

#[derive(Debug, Clone)]
pub(crate) struct BackendHealthEntry {
    pub(crate) state: BackendHealthState,
    pub(crate) failure_count: u32,
    pub(crate) last_probe_at: DateTime<Utc>,
    pub(crate) last_error: Option<String>,
    pub(crate) configuration_fingerprint: Option<String>,
    pub(crate) credential_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BackendHealthSnapshot {
    pub backend_id: String,
    pub state: BackendHealthState,
    pub failure_count: u32,
    pub last_probe_at: DateTime<Utc>,
    pub last_error: Option<String>,
    pub configuration_fingerprint: Option<String>,
    pub credential_id: Option<String>,
}

impl BackendHealthSnapshot {
    /// The operator-facing view of this node's latest measurement. The shared
    /// document never carries it, so this is where a failed probe's reason is read.
    pub fn probe_report(&self) -> serde_json::Value {
        serde_json::json!({
            "backend_id": self.backend_id,
            "state": self.state.as_str(),
            "failure_count": self.failure_count,
            "last_probe_at": self.last_probe_at.to_rfc3339(),
            "last_error": self.last_error,
            "configuration_fingerprint": self.configuration_fingerprint,
            "credential_id": self.credential_id,
        })
    }

    pub fn state_for(&self, backend: &InferenceBackend) -> Option<BackendHealthState> {
        let fingerprint = probe_configuration_fingerprint(backend);
        self.configuration_fingerprint
            .as_ref()
            .is_none_or(|measured| measured == &fingerprint)
            .then_some(self.state)
    }
}

#[derive(Clone)]
pub struct BackendHealthMap {
    inner: Arc<RwLock<RapidHashMap<String, BackendHealthEntry>>>,
    changed: watch::Sender<()>,
}

impl Default for BackendHealthMap {
    fn default() -> Self {
        let (changed, _) = watch::channel(());
        Self {
            inner: Arc::new(RwLock::new(RapidHashMap::default())),
            changed,
        }
    }
}

impl BackendHealthMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe_observations(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub async fn get(&self, backend_id: &str) -> Option<BackendHealthSnapshot> {
        self.inner
            .read()
            .await
            .get(backend_id)
            .map(|entry| snapshot_from_entry(backend_id, entry))
    }

    #[cfg(feature = "embedded-node")]
    pub async fn healthy_observed_at(
        &self,
        node: &defra_node::Node,
        node_did: &str,
        backend_id: &str,
    ) -> anyhow::Result<Option<DateTime<Utc>>> {
        let Some(observation) = self.get(backend_id).await else {
            return Ok(None);
        };
        let Some(backend) =
            crate::backends::registry::lookup_backend(node, node_did, backend_id).await?
        else {
            return Ok(None);
        };
        Ok(
            (observation.state_for(&backend) == Some(BackendHealthState::Healthy))
                .then_some(observation.last_probe_at),
        )
    }

    pub async fn snapshot(&self) -> RapidHashMap<String, BackendHealthSnapshot> {
        self.inner
            .read()
            .await
            .iter()
            .map(|(backend_id, entry)| (backend_id.clone(), snapshot_from_entry(backend_id, entry)))
            .collect()
    }

    pub async fn vetoed_backend_ids(&self) -> RapidHashSet<String> {
        self.inner
            .read()
            .await
            .iter()
            .filter(|(_, entry)| entry.state.blocks_routing())
            .map(|(backend_id, _)| backend_id.clone())
            .collect()
    }

    pub async fn measured_blocks_routing(&self, backend_id: &str) -> bool {
        self.inner
            .read()
            .await
            .get(backend_id)
            .is_some_and(|entry| entry.state.blocks_routing())
    }

    pub(crate) async fn get_model(
        &self,
        backend_id: &str,
        fingerprint: &str,
        threshold_k: u32,
    ) -> ((BackendHealthState, u32), BackendHealthState) {
        self.inner
            .read()
            .await
            .get(backend_id)
            .map(|entry| {
                let previous = (entry.state, entry.failure_count);
                let model = if entry
                    .configuration_fingerprint
                    .as_ref()
                    .is_some_and(|measured| measured != fingerprint)
                {
                    step_backend(previous, ProbeEvent::ConfigurationChanged, threshold_k)
                } else {
                    previous
                };
                (model, entry.state)
            })
            .unwrap_or((
                (BackendHealthState::Unknown, 0),
                BackendHealthState::Unknown,
            ))
    }

    pub(crate) async fn set_entry(&self, backend_id: String, entry: BackendHealthEntry) {
        self.inner.write().await.insert(backend_id, entry);
        self.changed.send_replace(());
    }

    pub(crate) async fn retain_backends(&self, backend_ids: &RapidHashSet<String>) {
        self.inner
            .write()
            .await
            .retain(|backend_id, _| backend_ids.contains(backend_id));
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn set_for_test(
        &self,
        backend_id: impl Into<String>,
        state: BackendHealthState,
        failure_count: u32,
    ) {
        self.set_entry(
            backend_id.into(),
            BackendHealthEntry {
                state,
                failure_count,
                last_probe_at: Utc::now(),
                last_error: None,
                configuration_fingerprint: None,
                credential_id: None,
            },
        )
        .await;
    }
}

fn snapshot_from_entry(backend_id: &str, entry: &BackendHealthEntry) -> BackendHealthSnapshot {
    BackendHealthSnapshot {
        backend_id: backend_id.to_string(),
        state: entry.state,
        failure_count: entry.failure_count,
        last_probe_at: entry.last_probe_at,
        last_error: entry.last_error.clone(),
        configuration_fingerprint: entry.configuration_fingerprint.clone(),
        credential_id: entry.credential_id.clone(),
    }
}

/// Probe errors are rendered from provider and credential error chains; the
/// bound keeps a misbehaving endpoint from filling memory, status or logs.
const MAX_PROBE_ERROR_CHARS: usize = 512;

fn bounded_probe_error(error: String) -> String {
    match error.char_indices().nth(MAX_PROBE_ERROR_CHARS) {
        Some((end, _)) => format!("{}...", &error[..end]),
        None => error,
    }
}

pub(crate) fn step_backend(
    prev: (BackendHealthState, u32),
    event: ProbeEvent,
    threshold_k: u32,
) -> (BackendHealthState, u32) {
    let threshold_k = threshold_k.max(1);
    match event {
        ProbeEvent::ProbeSuccess => (BackendHealthState::Healthy, 0),
        ProbeEvent::CredentialsRejected => (
            BackendHealthState::CredentialsRequired,
            prev.1.saturating_add(1),
        ),
        ProbeEvent::SubscriptionNotEntitled => (
            BackendHealthState::SubscriptionNotEntitled,
            prev.1.saturating_add(1),
        ),
        ProbeEvent::ConfigurationChanged => (BackendHealthState::Unknown, 0),
        ProbeEvent::ProbeFail => {
            let n = prev.1.saturating_add(1);
            if prev.0.readiness_reason().is_some() {
                (prev.0, n)
            } else if n >= threshold_k {
                (BackendHealthState::Unhealthy, n)
            } else {
                (BackendHealthState::Degraded, n)
            }
        }
    }
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn probe_outcomes_supply_the_lean_probe_events() {
        use gents_lean_vocab::families::proofs_backend_health_probe_event as family;
        for case in family::cases::<ProbeEvent, String>() {
            let outcome = match case.input.outcome.as_str() {
                "answered" => ProbeOutcome::Answered,
                "failed" => ProbeOutcome::Failed,
                "timed_out" => ProbeOutcome::TimedOut,
                other => panic!("unknown probe outcome {other:?}"),
            };
            case.check(probe_event(outcome, case.input.admitted_call_progressed));
        }
    }

    #[test]
    fn health_state_blocks_routing_matches_lean() {
        gents_lean_vocab::families::proofs_backend_health_health_state_blocks_routing::replay(
            |i| BackendHealthState::blocks_routing(i.health_state),
        );
    }
}
