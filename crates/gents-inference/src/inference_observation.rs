use std::sync::{Arc, Mutex};
use std::time::Duration;

use gents_loop::provider_activity::ActivityPhase;
use gents_loop::session_hook::{ProviderObservation, RetryReason};
use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};

pub const INFERENCE_ACTIVITY_PATH: &str = "/inference/activity";

const MAX_ACTIVE_OBSERVATIONS: usize = 256;
const SILENT_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub struct InferenceKey {
    pub node: String,
    pub session: String,
    pub request: String,
    pub generation: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceActivity {
    AwaitingProvider,
    Compacting,
    Waiting,
    Working,
    Retrying,
    /// Retrying a refusal no retry settles: the account must buy usage
    /// credits for this model, or the request must use another model.
    CreditsRequired,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InferenceSnapshot {
    pub node: String,
    pub session: String,
    pub request: String,
    pub generation: String,
    pub turn: usize,
    pub attempt: u32,
    pub sequence: u64,
    pub activity: InferenceActivity,
    /// The model the provider refused, while `activity` is
    /// [`InferenceActivity::CreditsRequired`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_model: Option<String>,
}

struct Entry {
    turn: usize,
    attempt: u32,
    sequence: u64,
    observation: Option<ProviderObservation>,
    /// The refusal that stood when the observed attempt began.
    carried_refusal: Option<String>,
    tools: RapidHashMap<String, std::time::Instant>,
    compaction: std::sync::Weak<CompactionObservation>,
}

impl Entry {
    /// The model the provider refuses this request until the account buys
    /// usage credits (Lean `ObservationRegistry.Observation.refusal`).
    fn refusal(&self) -> Option<&str> {
        match self.observation.as_ref()? {
            ProviderObservation::Retrying { reason, .. } => reason
                .as_ref()
                .map(|RetryReason::CreditsRequired { model }| model.as_str()),
            ProviderObservation::Attempt { activity, .. } => {
                let accepted = activity
                    .as_ref()
                    .is_some_and(|activity| activity.accepted());
                self.carried_refusal.as_deref().filter(|_| !accepted)
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct InferenceObservationRegistry(Arc<Mutex<RapidHashMap<InferenceKey, Entry>>>);

pub struct InferenceObservationGuard {
    registry: InferenceObservationRegistry,
    key: InferenceKey,
}

impl InferenceObservationRegistry {
    pub fn begin(&self, key: InferenceKey) -> Option<InferenceObservationGuard> {
        let mut entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if entries.len() >= MAX_ACTIVE_OBSERVATIONS || entries.contains_key(&key) {
            return None;
        }
        entries.insert(
            key.clone(),
            Entry {
                turn: 0,
                attempt: 0,
                sequence: 0,
                observation: None,
                carried_refusal: None,
                tools: Default::default(),
                compaction: Default::default(),
            },
        );
        Some(InferenceObservationGuard {
            registry: self.clone(),
            key,
        })
    }

    pub fn received_text_chunks(
        &self,
        key: &InferenceKey,
    ) -> Option<nuclei::sync::watch::Receiver<usize>> {
        let entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match entries.get(key)?.observation.as_ref()? {
            ProviderObservation::Attempt {
                activity: Some(activity),
                ..
            } => Some(activity.received_text_chunks()),
            _ => None,
        }
    }

    pub fn snapshot(&self, key: &InferenceKey) -> Option<InferenceSnapshot> {
        let mut entries = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries.get_mut(key)?;
        let compacting = entry.compaction.strong_count() > 0;
        let refused_model = entry
            .refusal()
            .filter(|_| !compacting && entry.tools.is_empty())
            .map(str::to_owned);
        let activity = if compacting {
            InferenceActivity::Compacting
        } else if !entry.tools.is_empty() {
            if entry
                .tools
                .values()
                .any(|started| started.elapsed() < SILENT_AFTER)
            {
                InferenceActivity::Working
            } else {
                InferenceActivity::Waiting
            }
        } else if refused_model.is_some() {
            InferenceActivity::CreditsRequired
        } else {
            match entry.observation.as_ref() {
                None => InferenceActivity::AwaitingProvider,
                Some(ProviderObservation::Retrying { .. }) => InferenceActivity::Retrying,
                Some(ProviderObservation::Attempt { activity, .. }) => {
                    match activity.as_ref().map(|activity| activity.phase()) {
                        Some(ActivityPhase::Active(last)) if last.elapsed() < SILENT_AFTER => {
                            InferenceActivity::Working
                        }
                        _ => InferenceActivity::Waiting,
                    }
                }
            }
        };
        entry.sequence = entry.sequence.checked_add(1)?;
        Some(InferenceSnapshot {
            node: key.node.clone(),
            session: key.session.clone(),
            request: key.request.clone(),
            generation: key.generation.clone(),
            turn: entry.turn,
            attempt: entry.attempt,
            sequence: entry.sequence,
            refused_model,
            activity,
        })
    }
}

pub struct ToolObservationGuard {
    owner: std::sync::Weak<InferenceObservationGuard>,
    id: String,
}

impl Drop for ToolObservationGuard {
    fn drop(&mut self) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let mut entries = owner.registry.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = entries.get_mut(&owner.key) {
            entry.tools.remove(&self.id);
        }
    }
}

pub struct CompactionObservation;

impl InferenceObservationGuard {
    #[must_use]
    pub fn begin_compaction(&self) -> Arc<CompactionObservation> {
        let mut entries = self.registry.0.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries
            .get_mut(&self.key)
            .expect("live request owns its observation");
        if let Some(active) = entry.compaction.upgrade() {
            return active;
        }
        let active = Arc::new(CompactionObservation);
        entry.compaction = Arc::downgrade(&active);
        active
    }

    pub fn begin_tool(self: &Arc<Self>, id: &str) -> ToolObservationGuard {
        let mut entries = self.registry.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = entries.get_mut(&self.key) {
            entry.tools.insert(id.to_owned(), std::time::Instant::now());
        }
        ToolObservationGuard {
            owner: Arc::downgrade(self),
            id: id.to_owned(),
        }
    }

    pub fn observe(&self, observation: ProviderObservation) {
        let mut entries = self.registry.0.lock().unwrap_or_else(|p| p.into_inner());
        let Some(entry) = entries.get_mut(&self.key) else {
            return;
        };
        let (turn, attempt) = match &observation {
            ProviderObservation::Attempt { turn, attempt, .. }
            | ProviderObservation::Retrying { turn, attempt, .. } => (*turn, *attempt),
        };
        if (turn, attempt) >= (entry.turn, entry.attempt) {
            entry.carried_refusal = entry
                .refusal()
                .filter(|_| turn == entry.turn)
                .map(str::to_owned);
            entry.turn = turn;
            entry.attempt = attempt;
            entry.observation = Some(observation);
        }
    }
}

impl Drop for InferenceObservationGuard {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.key);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::inference_observation_registry_activity as wire;
    use gents_loop::provider_activity::ProviderActivity;

    fn key() -> InferenceKey {
        InferenceKey {
            node: "node".into(),
            session: "session".into(),
            request: "request".into(),
            generation: "generation".into(),
        }
    }

    #[test]
    fn retry_and_turn_observations_are_fenced_and_removed_on_drop() {
        let registry = InferenceObservationRegistry::default();
        let guard = registry.begin(key()).unwrap();
        let activity = Arc::new(ProviderActivity::default());
        activity.touch();
        guard.observe(ProviderObservation::Attempt {
            turn: 0,
            attempt: 0,
            activity: Some(activity),
        });
        let first = registry.snapshot(&key()).unwrap();
        assert!(matches!(first.activity, InferenceActivity::Working));
        guard.observe(ProviderObservation::Retrying {
            turn: 0,
            attempt: 0,
            reason: None,
        });
        let retry = registry.snapshot(&key()).unwrap();
        assert!(matches!(retry.activity, InferenceActivity::Retrying));
        assert!(retry.sequence > first.sequence);
        guard.observe(ProviderObservation::Attempt {
            turn: 1,
            attempt: 0,
            activity: None,
        });
        guard.observe(ProviderObservation::Retrying {
            turn: 0,
            attempt: 1,
            reason: None,
        });
        let next = registry.snapshot(&key()).unwrap();
        assert_eq!((next.turn, next.attempt), (1, 0));
        assert!(matches!(next.activity, InferenceActivity::Waiting));
        drop(guard);
        assert!(registry.snapshot(&key()).is_none());
    }

    fn report_of(registry: &InferenceObservationRegistry) -> Option<wire::Report<String>> {
        let snapshot = registry.snapshot(&key())?;
        let activity = serde_json::to_value(snapshot.activity).unwrap();
        Some(wire::Report {
            activity: activity.as_str().unwrap().to_owned(),
            refused_model: snapshot.refused_model,
        })
    }

    fn observe_run(run: &wire::Run<String>) -> wire::Outcome<String> {
        let registry = InferenceObservationRegistry::default();
        let mut requests: RapidHashMap<u64, Arc<InferenceObservationGuard>> =
            RapidHashMap::default();
        let mut compactions: RapidHashMap<u64, Vec<Arc<CompactionObservation>>> =
            RapidHashMap::default();
        let mut tools: RapidHashMap<(u64, String), ToolObservationGuard> = RapidHashMap::default();
        let mut attempts: RapidHashMap<(u64, usize, u32), Arc<ProviderActivity>> =
            RapidHashMap::default();
        let mut reports = Vec::with_capacity(run.steps.len());
        for step in &run.steps {
            let turn = step.turn as usize;
            let attempt = step.attempt as u32;
            let position = (step.request, turn, attempt);
            match step.kind.as_str() {
                "open_request" => {
                    if let Some(guard) = registry.begin(key()) {
                        requests.insert(step.request, Arc::new(guard));
                    }
                }
                "close_request" => {
                    requests.remove(&step.request);
                }
                "begin_compaction" => {
                    if let Some(request) = requests.get(&step.request) {
                        compactions
                            .entry(step.request)
                            .or_default()
                            .push(request.begin_compaction());
                    }
                }
                "end_compaction" => {
                    compactions.entry(step.request).or_default().pop();
                }
                "open_tool" => {
                    if let Some(request) = requests.get(&step.request) {
                        let guard = request.begin_tool(&step.tool);
                        tools.insert((step.request, step.tool.clone()), guard);
                    }
                }
                "close_tool" => {
                    tools.remove(&(step.request, step.tool.clone()));
                }
                "attempt" => {
                    let activity = Arc::new(ProviderActivity::default());
                    attempts.insert(position, activity.clone());
                    requests[&step.request].observe(ProviderObservation::Attempt {
                        turn,
                        attempt,
                        activity: Some(activity),
                    });
                }
                "send" => attempts[&position].touch(),
                "accept" => attempts[&position].accept(),
                "settle" => attempts[&position].settle(),
                "retry" => {
                    requests[&step.request].observe(ProviderObservation::Retrying {
                        turn,
                        attempt,
                        reason: step
                            .refused
                            .clone()
                            .map(|model| RetryReason::CreditsRequired { model }),
                    });
                }
                other => unreachable!("unknown step kind {other}"),
            }
            reports.push(report_of(&registry));
        }
        wire::Outcome { reports }
    }

    #[test]
    fn observation_registry_matches_the_lean_model() {
        wire::replay::<String, String>(observe_run);
    }
}
