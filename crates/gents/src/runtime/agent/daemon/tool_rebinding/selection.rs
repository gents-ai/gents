use std::sync::Arc;

use gents_inference::resolved::visibility::ConfigurationVisibilityError;
use gents_inference::resolved::ResolvedConfiguration;
use gents_loop::loop_stream::{ProviderConfigurationGuard, ProviderConfigurationGuardError};

use super::{observe, Publication, RebindingSource, REBINDING_WAIT};

/// Lean `RuntimeReconcile.InFlightSelection.Answer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Proceed,
    Wait,
    Unavailable,
}

/// Lean `RuntimeReconcile.InFlightSelection.answer`.
fn answer(
    admitted_visible: bool,
    publication: Publication,
    current_visible: bool,
    expired: bool,
) -> Answer {
    match publication {
        _ if admitted_visible => Answer::Proceed,
        Publication::Unavailable => Answer::Unavailable,
        Publication::Runs if current_visible => Answer::Proceed,
        Publication::Runs | Publication::Older if expired => Answer::Unavailable,
        Publication::Runs | Publication::Older => Answer::Wait,
    }
}

/// The selection a running request's assemblies are checked under: the one
/// it was admitted with, until a generation publishes the agent's next one.
struct Followed {
    generation: u64,
    configuration: ResolvedConfiguration,
}

/// The provider-input guard of a request the slot claimed at `generation`
/// with `configuration`; it follows the agent to a newer generation's
/// selection once the admitted one is no longer visible.
pub(in crate::runtime::agent::daemon) fn following_guard(
    source: &RebindingSource,
    agent_did: &str,
    generation: u64,
    configuration: &ResolvedConfiguration,
) -> Option<ProviderConfigurationGuard> {
    if matches!(configuration, ResolvedConfiguration::Static) {
        return None;
    }
    let followed = Arc::new(nuclei::sync::Mutex::new(Followed {
        generation,
        configuration: configuration.clone(),
    }));
    let source = source.clone();
    let agent_did = agent_did.to_owned();
    Some(Arc::new(move || {
        let followed = followed.clone();
        let source = source.clone();
        let agent_did = agent_did.clone();
        Box::pin(async move {
            follow(&source, &agent_did, &mut *followed.lock().await)
                .await
                .map_err(|error| ProviderConfigurationGuardError::Unavailable(Box::new(error)))
        })
    }))
}

async fn visible(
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

async fn follow(
    source: &RebindingSource,
    agent_did: &str,
    followed: &mut Followed,
) -> Result<(), ConfigurationVisibilityError> {
    if visible(&followed.configuration).await? {
        return Ok(());
    }
    let Some(mut snapshots) = source.active_snapshots.receiver() else {
        return Err(ConfigurationVisibilityError::Unavailable);
    };
    let deadline = nuclei::time::Instant::now() + REBINDING_WAIT;
    loop {
        let snapshot = snapshots.borrow_and_update().clone();
        let observed = observe(&snapshot, followed.generation, agent_did).await;
        let expired = nuclei::time::Instant::now() >= deadline;
        match answer(false, observed.publication, observed.visible, expired) {
            Answer::Proceed => {
                if let Some(agent) = snapshot.agents.get(agent_did) {
                    *followed = Followed {
                        generation: snapshot.generation,
                        configuration: agent.configuration.clone(),
                    };
                }
                return Ok(());
            }
            Answer::Unavailable => return Err(ConfigurationVisibilityError::Unavailable),
            Answer::Wait => {
                nuclei::select! {
                    changed = snapshots.changed() => if changed.is_err() {
                        return Err(ConfigurationVisibilityError::Unavailable);
                    },
                    () = nuclei::time::sleep_until(deadline) => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn the_in_flight_selection_answer_replays_the_lean_owner() {
    gents_lean_vocab::families::runtime_reconcile_in_flight_selection_answer::replay::<
        Answer,
        Publication,
    >(|i| {
        answer(
            i.admitted_visible,
            i.publication,
            i.current_visible,
            i.expired,
        )
    });
}
