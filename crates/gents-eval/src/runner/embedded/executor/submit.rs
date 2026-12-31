use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::Value;

use super::action::{Delivery, DueSchedule};
use super::install::{
    bind_fixture_actors, create_document_with_signing, seed_schema_incompatible_outcome,
    SeedSigningTarget,
};
use super::outcome::{failed_fires, fire_failure_kind, FailedFires, FireFailure};
use super::scope::{resolve_trial_triggers, TrialScope, TrialScopeHandle};
use super::settle::{remaining_of, request_counts, Quiet};
use super::POLL;
use crate::runner::cluster::NodeHandle;
use crate::runner::embedded::home::RUNTIME_READY_TIMEOUT;
use crate::runner::embedded::observe::CollectionChanges;
use crate::runner::executor::StageSpec;
use crate::OutcomeKind;
use gents_observe::goal::{
    load_client_session_goal_observation_state, SessionGoalObservationState,
};
use gents_protocol::operations::request::MessageSendInput;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;

/// How long a seed stage without its own deadline waits for a trigger to fire
/// a request, or a seed that must be skipped waits for the home to be quiet.
/// No request exists yet, so no turn is bounded by it; a subject that never
/// configured the trigger would otherwise hold the trial forever.
const SEED_FIRE_WINDOW: Duration = Duration::from_secs(600);

#[derive(Debug)]
pub(super) enum StageSubmission {
    Submitted {
        request_id: String,
        /// Absent, the stage waits for the request's own terminal state.
        remaining: Option<Duration>,
    },
    /// A seed the automation had to skip (`already_quiet = true`, since
    /// `SeedStep::Pass` already proved the quiet window), or a callback delivery
    /// that settled without creating a request (`already_quiet = false`).
    Skipped { already_quiet: bool },
    Failed {
        kind: OutcomeKind,
        detail: Option<String>,
    },
}

/// Lean `Eval.SeedObservation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SeedObservation {
    pub(crate) expect_fire: bool,
    pub(crate) observable: bool,
    pub(crate) fired: bool,
    pub(crate) failures: Vec<FireFailure>,
    pub(crate) quiet: bool,
    pub(crate) window_ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeedStep {
    Wait,
    Observe,
    Pass,
    Fail(OutcomeKind),
}

/// Lean `Eval.seedStep`.
pub(crate) fn seed_step(observation: &SeedObservation) -> SeedStep {
    if !observation.observable {
        return SeedStep::Fail(OutcomeKind::Infrastructure);
    }
    if observation.fired {
        return if observation.expect_fire {
            SeedStep::Observe
        } else {
            SeedStep::Fail(OutcomeKind::ModelAcceptance)
        };
    }
    if let Some(kind) = fire_failure_kind(&observation.failures) {
        return SeedStep::Fail(kind);
    }
    match (
        observation.expect_fire,
        observation.quiet,
        observation.window_ended,
    ) {
        (true, _, true) => SeedStep::Fail(OutcomeKind::ModelAcceptance),
        (true, _, false) => SeedStep::Wait,
        (false, true, _) => SeedStep::Pass,
        (false, false, true) => SeedStep::Fail(OutcomeKind::Inconclusive),
        (false, false, false) => SeedStep::Wait,
    }
}

pub(super) async fn await_session_goal_observation_ready(
    access: &ConfigAccess,
    identity: &dyn NodeIdentity,
    node: &NodeHandle,
    session_id: &str,
    deadline: Option<Duration>,
) -> Result<()> {
    if !node.is_running() {
        return Ok(());
    }
    let node_did = node.did();
    let read =
        || load_client_session_goal_observation_state(access, identity, node_did, session_id);
    if !matches!(read().await?, SessionGoalObservationState::Unknown(_)) {
        return Ok(());
    }
    let mut changes = CollectionChanges::subscribe(access, "GoalObservation").await?;
    let wait_bound = deadline.map_or(RUNTIME_READY_TIMEOUT, |limit| {
        limit.min(RUNTIME_READY_TIMEOUT)
    });
    let timeout_at = nuclei::time::Instant::now() + wait_bound;
    loop {
        if !node.is_running() {
            return Ok(());
        }
        if !matches!(read().await?, SessionGoalObservationState::Unknown(_)) {
            return Ok(());
        }
        nuclei::select! {
            biased;
            () = node.wait_exited() => return Ok(()),
            received = nuclei::time::timeout_at(timeout_at, changes.recv()) => match received {
                Ok(Some(())) => {}
                Ok(None) | Err(_) => return Ok(()),
            }
        }
    }
}

pub(super) async fn submit_stage(
    access: &ConfigAccess,
    identity: &dyn NodeIdentity,
    node_did: &str,
    session_id: &str,
    agent_did: &str,
    stage: &StageSpec,
    request_id: &str,
) -> Result<()> {
    gents::operations::request::send(
        access,
        identity,
        MessageSendInput {
            node_did: node_did.to_owned(),
            session_id: Some(session_id.to_owned()),
            agent_did: Some(agent_did.to_string()),
            request_id: Some(request_id.to_string()),
            content: stage.prompt.clone(),
            ..Default::default()
        },
    )
    .await
    .context("submitting the evaluator's stage request")?;
    Ok(())
}

pub(super) async fn await_event_sources(node: &NodeHandle) -> Result<()> {
    node.wait_event_sources_ready(RUNTIME_READY_TIMEOUT)
        .await
        .map_err(anyhow::Error::from)
}

#[cfg(test)]
pub(super) async fn seed_and_await_fire(
    node: &NodeHandle,
    access: &ConfigAccess,
    evaluator_did: &str,
    scope: &TrialScopeHandle,
    stage: &StageSpec,
    trusted_schema: Option<&SeedSigningTarget>,
) -> Result<(Option<String>, StageSubmission)> {
    await_event_sources(node).await?;
    let since = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    seed_and_await_fire_ready(
        &FireWait {
            node,
            access,
            scope,
            stage,
            since: &since,
            quiet_for: super::settle::SETTLE_QUIET,
        },
        evaluator_did,
        trusted_schema,
        true,
    )
    .await
}

/// `wait.since` precedes the seed document's write.
pub(super) async fn seed_and_await_fire_ready(
    wait: &FireWait<'_>,
    evaluator_did: &str,
    trusted_schema: Option<&SeedSigningTarget>,
    seen_prompt_stage: bool,
) -> Result<(Option<String>, StageSubmission)> {
    let FireWait {
        node,
        access,
        scope,
        stage,
        ..
    } = *wait;
    let seed = stage.seed.as_ref().context("stage has no seed document")?;
    anyhow::ensure!(
        !seed.expired_client_request,
        "expired client requests are trial fixtures, not event seeds"
    );
    let doc_id = match create_document_with_signing(
        access,
        "eval.trial.seed_document",
        &seed.collection,
        &bind_fixture_actors(&seed.document, node.did(), evaluator_did),
        trusted_schema,
    )
    .await
    {
        Ok(doc_id) => doc_id,
        Err(error)
            if gents_store::config_client::is_permanent_write_rejection_error(error.as_ref()) =>
        {
            return Ok((
                None,
                StageSubmission::Failed {
                    kind: seed_schema_incompatible_outcome(seen_prompt_stage),
                    detail: Some(format!("{error:#}")),
                },
            ));
        }
        Err(error) => return Err(error),
    };
    scope.record_seed_doc(&doc_id);
    tracing::debug!(collection = %seed.collection, doc_id = %doc_id, "eval seed document written");
    let submission = await_fire(
        wait,
        &mut Watched::Seed {
            doc_id: &doc_id,
            collection: &seed.collection,
            quiet: Quiet::default(),
        },
    )
    .await?;
    Ok((Some(doc_id), submission))
}

/// The trial a stage waits in for what it caused to fire.
pub(super) struct FireWait<'a> {
    pub(super) node: &'a NodeHandle,
    pub(super) access: &'a ConfigAccess,
    pub(super) scope: &'a TrialScopeHandle,
    pub(super) stage: &'a StageSpec,
    pub(super) since: &'a str,
    pub(super) quiet_for: Duration,
}

/// What a stage caused and now watches fire.
pub(super) enum Watched<'a> {
    Seed {
        doc_id: &'a str,
        collection: &'a str,
        quiet: Quiet,
    },
    Schedule(DueSchedule),
    Delivery(Delivery),
}

impl Watched<'_> {
    async fn observe(&mut self, wait: &FireWait<'_>) -> Result<SeedRead> {
        match self {
            Self::Seed { doc_id, quiet, .. } => {
                let current = wait.scope.snapshot();
                observe_seed(
                    wait.access,
                    &current,
                    wait.since,
                    doc_id,
                    wait.stage.expect_fire,
                    quiet,
                    wait.quiet_for,
                )
                .await
            }
            Self::Schedule(due) => due.observe(wait).await,
            Self::Delivery(delivery) => delivery.observe(wait).await,
        }
    }

    fn fired_for(&self) -> String {
        match self {
            Self::Seed { collection, .. } => format!("the {collection} seed"),
            Self::Schedule(due) => format!("the due schedule trigger {}", due.trigger_id),
            Self::Delivery(delivery) => {
                format!("the delivery to callback binding {}", delivery.binding_id)
            }
        }
    }

    fn unfired(&self, expect_fire: bool, window: Duration) -> String {
        match self {
            Self::Seed { collection, .. } if expect_fire => {
                format!("no trigger fired a request within {window:?} of seeding {collection}")
            }
            Self::Seed { collection, .. } => {
                format!("the trial home was not quiet within {window:?} of seeding {collection}")
            }
            Self::Schedule(due) => format!(
                "schedule trigger {} fired no request within {window:?} of being made due",
                due.trigger_id
            ),
            Self::Delivery(delivery) => format!(
                "callback binding {} settled no invocation within {window:?} of its delivery",
                delivery.binding_id
            ),
        }
    }
}

/// Waits, by Lean `Eval.seedStep`, for what `watched` caused to fire.
pub(super) async fn await_fire(
    wait: &FireWait<'_>,
    watched: &mut Watched<'_>,
) -> Result<StageSubmission> {
    let deadline = wait.stage.deadline_secs.map(Duration::from_secs);
    let expect_fire = wait.stage.expect_fire;
    let started = Instant::now();
    let window = deadline.unwrap_or(SEED_FIRE_WINDOW);
    loop {
        let window_ended = started.elapsed() >= window;
        let read = watched.observe(wait).await;
        let observable = read.is_ok() && wait.node.is_running();
        let seen = read.as_ref().ok();
        let observation = SeedObservation {
            expect_fire,
            observable,
            fired: seen.is_some_and(|seen| seen.fired.is_some()),
            failures: seen
                .map(|seen| seen.fires.failures.clone())
                .unwrap_or_default(),
            quiet: seen.is_some_and(|seen| seen.quiet),
            window_ended,
        };
        return Ok(match seed_step(&observation) {
            SeedStep::Wait => {
                nuclei::time::sleep(POLL).await;
                continue;
            }
            SeedStep::Observe if matches!(watched, Watched::Delivery(_)) => {
                StageSubmission::Skipped {
                    already_quiet: false,
                }
            }
            SeedStep::Observe => {
                let request_id = seen
                    .and_then(|seen| seen.fired.as_ref())
                    .map(|(request_id, _)| request_id.clone())
                    .context("an observed seed fired no request")?;
                wait.scope.record_stage_request(&request_id);
                StageSubmission::Submitted {
                    request_id,
                    remaining: remaining_of(deadline, started),
                }
            }
            SeedStep::Pass => StageSubmission::Skipped {
                already_quiet: true,
            },
            SeedStep::Fail(kind) => StageSubmission::Failed {
                kind,
                detail: Some(seed_failure_detail(
                    &read,
                    observable,
                    expect_fire,
                    watched,
                    window,
                )),
            },
        });
    }
}

/// What ended a seed stage that failed, for its verdicts to carry.
fn seed_failure_detail(
    read: &Result<SeedRead>,
    observable: bool,
    expect_fire: bool,
    watched: &Watched<'_>,
    window: Duration,
) -> String {
    match read {
        Err(error) => format!("the seed could not be observed: {error:#}"),
        Ok(_) if !observable => "the trial runtime exited while the seed was observed".into(),
        Ok(SeedRead {
            fired: Some((request_id, trigger)),
            ..
        }) => format!(
            "trigger {} fired request {request_id} for {}",
            trigger.as_deref().unwrap_or("unknown"),
            watched.fired_for()
        ),
        Ok(SeedRead {
            fires:
                FailedFires {
                    detail: Some(detail),
                    ..
                },
            ..
        }) => detail.clone(),
        Ok(_) => watched.unfired(expect_fire, window),
    }
}

pub(super) struct SeedRead {
    pub(super) fires: FailedFires,
    pub(super) quiet: bool,
    pub(super) fired: Option<(String, Option<String>)>,
}

/// Fires are read after failures and quiet, so a request written meanwhile
/// is seen and takes precedence.
async fn observe_seed(
    access: &ConfigAccess,
    scope: &TrialScope,
    since: &str,
    doc_id: &str,
    expect_fire: bool,
    quiet: &mut Quiet,
    quiet_for: Duration,
) -> Result<SeedRead> {
    let fires = failed_fires(access, scope, since, Some(doc_id)).await?;
    let quiet = !expect_fire
        && quiet.observe(
            request_counts(access, scope).await?,
            Instant::now(),
            quiet_for,
        );
    let fired = fired_request(access, scope, doc_id).await?;
    Ok(SeedRead {
        fires,
        quiet,
        fired,
    })
}

/// The first request a trial-owned trigger fired for `doc_id`, and that trigger.
pub(super) async fn fired_request(
    access: &ConfigAccess,
    scope: &TrialScope,
    doc_id: &str,
) -> Result<Option<(String, Option<String>)>> {
    let query = format!(
        r#"{{ AgentRequest(filter: {{ node_did: {{ _eq: "{}" }}, caused_by_source_doc_id: {{ _eq: "{}" }} }}, order: {{ created_at: ASC }}) {{ request_id caused_by_trigger_id }} }}"#,
        escape_graphql_string(&scope.node_did),
        escape_graphql_string(doc_id)
    );
    let response = access.execute(&query).await?;
    let rows = response
        .get("data")
        .and_then(|data| data.get("AgentRequest"))
        .and_then(Value::as_array)
        .context("observing the evaluator-visible triggered requests")?;
    if rows.is_empty() {
        return Ok(None);
    }
    let owned_triggers = resolve_trial_triggers(access, scope).await?;
    Ok(rows.iter().find_map(|row| {
        let request_id = row.get("request_id")?.as_str()?.to_owned();
        let trigger_id = row
            .get("caused_by_trigger_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(ToOwned::to_owned);
        match trigger_id.as_deref() {
            Some(id) if owned_triggers.contains(id) => Some((request_id, trigger_id)),
            _ => None,
        }
    }))
}

#[cfg(test)]
mod tests;
