use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_inference::resolved::visibility::ConfigurationVisibilityError;
use gents_inference::resolved::{ResolvedAgent, ResolvedConfiguration};
use gents_loop::loop_stream::{
    AdoptedTurnSettings, ProviderConfigurationGuard, ProviderConfigurationGuardError,
    TurnSelectionRefresh,
};
use nuclei::sync::{watch, CancellationToken};

use crate::runtime::agent::runtime::slot_tools::ActiveSnapshots;

/// Bounded wait for the control watcher to activate a replacement generation
/// after a committed profile switch revokes the superseded selection.
const SELECTION_REFRESH_WAIT: Duration =
    crate::runtime::agent::runtime::control_watcher::CONTROL_RECONCILE_DEBOUNCE.saturating_mul(2);

/// Lean `RuntimeReconcile.InFlightSelection.Publication`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum Publication {
    Older,
    AwaitingProbe,
    Unavailable,
    Runs,
}

/// Lean `RuntimeReconcile.InFlightSelection.Action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum Action {
    Keep,
    Adopt,
    DrainAdmitted,
    Wait,
    Pause,
}

/// Lean `RuntimeReconcile.InFlightSelection.decide`.
pub(in crate::runtime::agent) fn decide(
    admitted_visible: bool,
    publication: Publication,
    replacement_visible: bool,
    compatible: bool,
    expired: bool,
) -> Action {
    if admitted_visible {
        Action::Keep
    } else {
        match publication {
            Publication::Unavailable => Action::Pause,
            Publication::Older | Publication::AwaitingProbe => {
                if expired {
                    Action::Pause
                } else {
                    Action::Wait
                }
            }
            Publication::Runs => {
                if replacement_visible {
                    if compatible {
                        Action::Adopt
                    } else {
                        Action::DrainAdmitted
                    }
                } else if expired {
                    Action::Pause
                } else {
                    Action::Wait
                }
            }
        }
    }
}

/// Whether `replacement` executes against the same admitted provider wire and
/// model, so its turn-level execution settings can be adopted at a turn
/// boundary without switching backends or wires mid-request.
pub(in crate::runtime::agent) fn compatible_provider_execution(
    admitted: &ResolvedAgent,
    replacement: &ResolvedAgent,
) -> bool {
    admitted.backend_id == replacement.backend_id
        && admitted.model_name == replacement.model_name
        && admitted.backend_provider_kind == replacement.backend_provider_kind
        && admitted.openai_wire_api == replacement.openai_wire_api
        && admitted.backend_endpoint == replacement.backend_endpoint
}

struct BoundSelection {
    generation: u64,
    configuration: ResolvedConfiguration,
    staged_settings: Option<AdoptedTurnSettings>,
}

/// Tracks one in-flight request's configuration selection across turns so a
/// profile switch never fails a running turn and genuine unavailability pauses
/// in a resumable state instead of failing.
pub(super) struct InFlightSelection {
    agent_did: String,
    active_snapshots: Option<ActiveSnapshots>,
    admitted: Arc<ResolvedAgent>,
    state: nuclei::sync::Mutex<BoundSelection>,
    wait_bound: Duration,
    request_deadline: Option<DateTime<Utc>>,
    request_token: CancellationToken,
    shutdown: watch::Receiver<bool>,
}

impl InFlightSelection {
    pub(super) fn new(
        admitted: Arc<ResolvedAgent>,
        slot_generation: u64,
        active_snapshots: Option<ActiveSnapshots>,
        request_deadline: Option<DateTime<Utc>>,
        request_token: CancellationToken,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        let agent_did = admitted.agent_did.clone();
        let configuration = admitted.configuration.clone();
        Self {
            agent_did,
            active_snapshots,
            admitted,
            state: nuclei::sync::Mutex::new(BoundSelection {
                generation: slot_generation,
                configuration,
                staged_settings: None,
            }),
            wait_bound: SELECTION_REFRESH_WAIT,
            request_deadline,
            request_token,
            shutdown,
        }
    }

    pub(super) async fn sync_bound(&self, generation: u64, configuration: ResolvedConfiguration) {
        let mut bound = self.state.lock().await;
        if generation >= bound.generation {
            bound.generation = generation;
            bound.configuration = configuration;
        }
    }

    pub(super) fn configuration_guard(self: &Arc<Self>) -> Option<ProviderConfigurationGuard> {
        if matches!(self.admitted.configuration, ResolvedConfiguration::Static) {
            return None;
        }
        let selection = Arc::clone(self);
        Some(Arc::new(move || {
            let selection = Arc::clone(&selection);
            Box::pin(async move {
                selection
                    .ensure_selection(false)
                    .await
                    .map(|_| ())
                    .map_err(|error| ProviderConfigurationGuardError::Unavailable(Box::new(error)))
            })
        }))
    }

    pub(super) fn turn_selection_refresh(self: &Arc<Self>) -> Option<TurnSelectionRefresh> {
        if matches!(self.admitted.configuration, ResolvedConfiguration::Static) {
            return None;
        }
        let selection = Arc::clone(self);
        Some(Arc::new(move || {
            let selection = Arc::clone(&selection);
            Box::pin(async move {
                selection
                    .ensure_selection(true)
                    .await
                    .map_err(|error| ProviderConfigurationGuardError::Unavailable(Box::new(error)))
            })
        }))
    }

    async fn ensure_selection(
        &self,
        at_turn_boundary: bool,
    ) -> Result<Option<AdoptedTurnSettings>, ConfigurationVisibilityError> {
        let mut bound = self.state.lock().await;
        let admitted_visible = check_visible(&bound.configuration).await?;
        if decide(admitted_visible, Publication::Older, false, false, false) == Action::Keep {
            return Ok(if at_turn_boundary {
                bound.staged_settings.take()
            } else {
                None
            });
        }

        let Some(mut snapshots) = self
            .active_snapshots
            .as_ref()
            .and_then(ActiveSnapshots::receiver)
        else {
            return Err(ConfigurationVisibilityError::Unavailable);
        };

        let deadline = wait_deadline(self.wait_bound, self.request_deadline);
        let mut shutdown = self.shutdown.clone();
        loop {
            let snapshot = snapshots.borrow_and_update().clone();
            let (publication, replacement) = observe(&snapshot, bound.generation, &self.agent_did);
            let (replacement_visible, compatible) = match replacement {
                Some(agent) => (
                    check_visible(&agent.configuration).await?,
                    compatible_provider_execution(&self.admitted, agent),
                ),
                None => (false, false),
            };
            let expired = nuclei::time::Instant::now() >= deadline
                || self.request_token.is_cancelled()
                || *shutdown.borrow();
            match decide(false, publication, replacement_visible, compatible, expired) {
                Action::Keep => {
                    return Ok(if at_turn_boundary {
                        bound.staged_settings.take()
                    } else {
                        None
                    });
                }
                Action::Adopt => {
                    let agent = replacement.expect("adopt requires a runnable replacement");
                    tracing::info!(
                        agent_did = %self.agent_did,
                        from_generation = bound.generation,
                        to_generation = snapshot.generation,
                        profile_id = ?agent.profile_id,
                        "in-flight request adopted compatible replacement configuration"
                    );
                    bound.generation = snapshot.generation;
                    bound.configuration = agent.configuration.clone();
                    let settings = crate::turn::completion_factory::adopted_turn_settings(agent);
                    if at_turn_boundary {
                        bound.staged_settings = None;
                        return Ok(Some(settings));
                    }
                    bound.staged_settings = Some(settings);
                    return Ok(None);
                }
                Action::DrainAdmitted => {
                    let agent =
                        replacement.expect("drain_admitted requires a runnable replacement");
                    tracing::info!(
                        agent_did = %self.agent_did,
                        from_generation = bound.generation,
                        to_generation = snapshot.generation,
                        profile_id = ?agent.profile_id,
                        "in-flight request keeping admitted execution after incompatible profile switch"
                    );
                    bound.generation = snapshot.generation;
                    bound.configuration = agent.configuration.clone();
                    bound.staged_settings = None;
                    return Ok(None);
                }
                Action::Pause => {
                    tracing::warn!(
                        agent_did = %self.agent_did,
                        bound_generation = bound.generation,
                        active_generation = snapshot.generation,
                        ?publication,
                        replacement_visible,
                        expired,
                        "in-flight request configuration is unavailable; pausing in resumable state"
                    );
                    return Err(ConfigurationVisibilityError::Unavailable);
                }
                Action::Wait => {
                    nuclei::select! {
                        biased;
                        _ = self.request_token.cancelled() => {
                            return Err(ConfigurationVisibilityError::Unavailable);
                        }
                        _ = shutdown.changed() => {
                            return Err(ConfigurationVisibilityError::Unavailable);
                        }
                        changed = snapshots.changed() => {
                            if changed.is_err() {
                                return Err(ConfigurationVisibilityError::Unavailable);
                            }
                        }
                        () = nuclei::time::sleep_until(deadline) => {}
                    }
                }
            }
        }
    }
}

async fn check_visible(
    configuration: &ResolvedConfiguration,
) -> Result<bool, ConfigurationVisibilityError> {
    match configuration {
        ResolvedConfiguration::Static => Ok(true),
        ResolvedConfiguration::Documents(selection) => match selection.check().await {
            Ok(()) => Ok(true),
            Err(ConfigurationVisibilityError::Unavailable) => Ok(false),
            Err(error) => Err(error),
        },
    }
}

fn observe<'a>(
    snapshot: &'a ActiveRuntimeSnapshot,
    bound_generation: u64,
    agent_did: &str,
) -> (Publication, Option<&'a Arc<ResolvedAgent>>) {
    if snapshot.generation <= bound_generation {
        return (Publication::Older, None);
    }
    if let Some(agent) = snapshot.agents.get(agent_did) {
        return (Publication::Runs, Some(agent));
    }
    if snapshot
        .unavailable_agents
        .get(agent_did)
        .is_some_and(|unavailable| unavailable.awaiting_first_probe)
    {
        return (Publication::AwaitingProbe, None);
    }
    (Publication::Unavailable, None)
}

fn wait_deadline(
    wait_bound: Duration,
    request_deadline: Option<DateTime<Utc>>,
) -> nuclei::time::Instant {
    let now = nuclei::time::Instant::now();
    let bounded = now + wait_bound;
    let Some(request_deadline) = request_deadline else {
        return bounded;
    };
    let remaining = (request_deadline - Utc::now())
        .to_std()
        .unwrap_or(Duration::ZERO);
    bounded.min(now + remaining)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_selection_decision_replays_the_lean_owner() {
        gents_lean_vocab::families::runtime_reconcile_in_flight_selection_decide::replay::<
            Action,
            Publication,
        >(|i| {
            decide(
                i.admitted_visible,
                i.publication,
                i.replacement_visible,
                i.compatible,
                i.expired,
            )
        });
    }
}
