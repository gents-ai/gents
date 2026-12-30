use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::Result;
use futures::future::BoxFuture;
use nuclei::sync::CancellationToken;
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::json;

use crate::runner::{
    Capture, ClusterError, Isolation, PooledProvenance, PooledWaveSpec, PooledWorkload,
    ScriptedExecutor, TrialEvidence, TrialExecutor, TrialLocator, TrialSpec, WaveOracleReport,
};

fn default_locator() -> TrialLocator {
    TrialLocator {
        trial_node_did: "did:key:trial".into(),
        peer_node_dids: Vec::new(),
        session_id: "session".into(),
        home_hint: None,
    }
}

fn default_passed_evidence() -> TrialEvidence {
    ScriptedExecutor::passed_evidence("did:key:trial", "check", "findings", vec![json!({})])
}

/// Test double for pooled wave lifecycle, cross-suite wave packing, provenance
/// recording, concurrency tracking, mixed Auto routing, retries, and after-wave
/// oracle leak failures.
pub struct PooledScriptedExecutor {
    pub waves_started: Mutex<Vec<PooledWaveSpec>>,
    pub waves_finished: Mutex<Vec<(String, bool)>>,
    pub dedicated_trials: Mutex<Vec<String>>,
    pub executed_trials: Mutex<Vec<String>>,
    pub active_trials: AtomicUsize,
    pub peak_active_trials: AtomicUsize,
    pub active_wave_by_trial: Mutex<RapidHashMap<String, (String, PooledWaveSpec)>>,
    pub inject_leak_on_wave: Option<String>,
    not_evidence_first_attempt_cases: BTreeSet<String>,
    retry_attempts_seen: Mutex<RapidHashMap<String, usize>>,
}

impl Default for PooledScriptedExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl PooledScriptedExecutor {
    pub fn new() -> Self {
        Self {
            waves_started: Mutex::new(Vec::new()),
            waves_finished: Mutex::new(Vec::new()),
            dedicated_trials: Mutex::new(Vec::new()),
            executed_trials: Mutex::new(Vec::new()),
            active_trials: AtomicUsize::new(0),
            peak_active_trials: AtomicUsize::new(0),
            active_wave_by_trial: Mutex::new(RapidHashMap::new()),
            inject_leak_on_wave: None,
            not_evidence_first_attempt_cases: BTreeSet::new(),
            retry_attempts_seen: Mutex::new(RapidHashMap::new()),
        }
    }

    pub fn with_injected_leak(mut self, wave_suffix: impl Into<String>) -> Self {
        self.inject_leak_on_wave = Some(wave_suffix.into());
        self
    }

    pub fn with_first_attempt_not_evidence(mut self, case_id: impl Into<String>) -> Self {
        self.not_evidence_first_attempt_cases.insert(case_id.into());
        self
    }
}

impl TrialExecutor for PooledScriptedExecutor {
    fn isolation(&self) -> Isolation {
        Isolation::Process
    }

    fn wants_script_key(&self) -> bool {
        true
    }

    fn supports_pooled(&self) -> bool {
        true
    }

    fn begin_pooled_wave<'a>(&'a self, spec: &'a PooledWaveSpec) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let server_id = format!("srv-{}", spec.wave_id);
            self.waves_started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(spec.clone());
            let mut active = self
                .active_wave_by_trial
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for trial_id in &spec.co_tenants {
                active.insert(trial_id.clone(), (server_id.clone(), spec.clone()));
            }
            Ok(server_id)
        })
    }

    fn finish_pooled_wave<'a>(
        &'a self,
        wave_id: &'a str,
        run_oracle: bool,
    ) -> BoxFuture<'a, Result<WaveOracleReport>> {
        Box::pin(async move {
            self.waves_finished
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((wave_id.to_owned(), run_oracle));
            self.active_wave_by_trial
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|_, (_, spec)| spec.wave_id != wave_id);
            if run_oracle
                && self
                    .inject_leak_on_wave
                    .as_deref()
                    .is_some_and(|suffix| wave_id.ends_with(suffix))
            {
                return Err(ClusterError::CrossTenantLeak {
                    server_id: format!("srv-{wave_id}"),
                    wave_id: wave_id.to_owned(),
                    co_tenants: vec!["tenant-a".into(), "tenant-b".into()],
                    leak_count: 1,
                    detail: "injected cross-tenant leak".into(),
                }
                .into());
            }
            Ok(WaveOracleReport {
                server_id: format!("srv-{wave_id}"),
                wave_id: wave_id.to_owned(),
                probes_run: 2,
                leaks: Vec::new(),
            })
        })
    }

    fn provision<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move { default_locator() })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let active = self.active_trials.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak_active_trials.fetch_max(active, Ordering::SeqCst);
            self.executed_trials
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(spec.trial_id.clone());

            let is_not_evidence = spec.script_key.as_ref().is_some_and(|key| {
                if !self.not_evidence_first_attempt_cases.contains(&key.case_id) {
                    return false;
                }
                let mut seen = self
                    .retry_attempts_seen
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let count = seen.entry(key.case_id.clone()).or_insert(0);
                *count += 1;
                *count == 1
            });
            let mut evidence = if is_not_evidence {
                ScriptedExecutor::not_evidence("did:key:trial")
            } else {
                default_passed_evidence()
            };

            let pooled = self
                .active_wave_by_trial
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&spec.trial_id)
                .cloned();
            if let Some((server_id, wave)) = pooled {
                let workload = wave
                    .workloads
                    .get(&spec.trial_id)
                    .copied()
                    .unwrap_or(PooledWorkload::StrictAcp);
                evidence.pooled = Some(PooledProvenance {
                    server_id,
                    wave_id: wave.wave_id,
                    co_tenants: wave.co_tenants,
                    pooled_workload: workload,
                });
            } else {
                self.dedicated_trials
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(spec.trial_id.clone());
            }
            self.active_trials.fetch_sub(1, Ordering::SeqCst);
            evidence
        })
    }

    fn recollect<'a>(
        &'a self,
        _at: &'a TrialLocator,
        _captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move { None })
    }
}
