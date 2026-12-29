//! The observer's wake arm and recovery sweep for plugin job rows.

use std::sync::Arc;

use anyhow::{Context, Result};
use gents_protocol::job::JobPin;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde_json::Value;

use super::admit::{is_stalled, live_count, terminal_count, Refusal, StepRow};
use super::control::{kill, KillCause};
use super::driver::{load_lifecycle, read_step_row, JobDriver, StepOutcome};
use super::input::live_job_settings;
use super::origin::engine_guard;
use super::records::read_progress;
use gents_documents::plugin_coordinate::parse_coordinate;

use gents_session::request::binding::load_agent_request_by_doc_id_with_access;
use gents_store::config_client::ConfigAccess;
#[cfg(test)]
use gents_store::graphql::escape_graphql_string;

/// Lean `PluginJobRow` for one job row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryFacts {
    pub running: bool,
    pub session_stopped: bool,
    pub terminal_children: u32,
    pub observed: u32,
    pub live: u32,
    pub step_new: u32,
    pub deadline_expired: bool,
    pub available: Result<(), Refusal>,
    pub stepped: bool,
    /// Lean `stepInFlight`: a step of the row is running.
    pub in_flight: bool,
}

/// Raw observations projected by Lean `PluginJob.RecoveryTrace.project`.
pub struct DurableRead {
    pub session_stopped: bool,
    pub now_millis: u64,
    pub available: Result<(), Refusal>,
    pub progress_revision: u64,
    pub in_flight: bool,
}

pub fn facts_from_durable_read(
    row: &StepRow,
    lifecycle_running: bool,
    pin: &JobPin,
    read: DurableRead,
) -> RecoveryFacts {
    RecoveryFacts {
        running: lifecycle_running,
        session_stopped: read.session_stopped,
        terminal_children: terminal_count(row) as u32,
        observed: row.observed_terminal,
        live: live_count(row) as u32,
        step_new: 0,
        deadline_expired: pin.adopted_at + pin.ceiling_at_pin.max_wall_secs * 1000
            <= read.now_millis,
        available: if read.session_stopped {
            Err(Refusal::NotAvailable)
        } else {
            read.available
        },
        stepped: read.progress_revision > 1,
        in_flight: read.in_flight,
    }
}

/// What one application of Lean's `pluginJobRecover` does to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickAction {
    Untouched,
    Kill(KillCause),
    Step,
}

/// Lean `pluginJobRecover`, first application: terminal rows are left alone;
/// stopped sessions cancel their jobs; deadline and availability failures kill
/// the row. Other rows with a step in flight are left to that step. A stalled
/// row is killed; unobserved terminals or an unstepped adopted row re-drive one
/// step; any other row is left alone.
pub fn tick_action(facts: &RecoveryFacts) -> TickAction {
    if !facts.running {
        return TickAction::Untouched;
    }
    if facts.session_stopped {
        return TickAction::Kill(KillCause::Stop);
    }
    if facts.deadline_expired {
        return TickAction::Kill(KillCause::Deadline);
    }
    if let Err(refusal) = facts.available {
        return TickAction::Kill(KillCause::FailClosed(refusal));
    }
    if facts.in_flight {
        return TickAction::Untouched;
    }
    if !facts.stepped && facts.live == 0 && facts.observed >= facts.terminal_children {
        return TickAction::Step;
    }
    if is_stalled(
        facts.live,
        facts.observed,
        facts.terminal_children,
        facts.step_new,
    ) {
        return TickAction::Kill(KillCause::FailClosed(Refusal::Stalled));
    }
    if facts.observed < facts.terminal_children {
        TickAction::Step
    } else {
        TickAction::Untouched
    }
}

/// Lean `pluginJobStepInvocationAllowed`: stale observers do not invoke a
/// guest after the canonical job row has already reached a terminal state.
pub fn step_invocation_allowed(row_running: bool, session_stopped: bool) -> bool {
    row_running && !session_stopped
}

pub(super) fn step_commit_allowed(session_stopped: bool, delivered: u32, current: u32) -> bool {
    step_invocation_allowed(true, session_stopped) && delivered == current
}

/// Lean `pluginJobRecoverySweep`: one tick per running local job row, that is
/// `pluginJobRecover` applied twice. The first application kills the row or
/// re-drives one step; the second is the stall rule over the row that step
/// left, because admission reads the terminals the step had not yet observed
/// as news. A row whose step is already in flight is left to that step.
/// Returns the number of rows ticked.
pub async fn redrive_running_jobs(driver: &Arc<JobDriver>, actor: &identity::Did) -> Result<usize> {
    let runtime = driver.runtime();
    let access = runtime.agent_access(actor)?;
    let response = {
        use gents_protocol::document_query::{
            fields::agent_tool_call as fields, Filter, Query, Selection,
        };
        let mut query = Query::select(
            Selection::doc_id()
                .field(fields::REQUEST_DOC_ID)
                .field(fields::JOB_PIN),
        )
        .filter(Filter::eq(fields::LIFECYCLE_STATE, "running"));
        if let Some(did) = runtime.node.node_identity_did() {
            query = query.filter(Filter::eq(fields::NODE_DID, did));
        }
        let rendered = query.render();
        access.read(&rendered).await?
    };
    let rows = response
        .pointer("/data/AgentToolCall")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut ticked = 0;
    for row in rows {
        let (Some(row_doc_id), Some(request_doc_id), Some(pin)) = (
            row.get("_docID").and_then(Value::as_str),
            row.get("request_doc_id").and_then(Value::as_str),
            row.get("job_pin")
                .filter(|pin| !pin.is_null())
                .and_then(|pin| serde_json::from_value::<JobPin>(pin.clone()).ok()),
        ) else {
            continue;
        };
        match tick(driver, &access, actor, row_doc_id, request_doc_id, &pin).await {
            Ok(true) => ticked += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(
                row_doc_id,
                error = %format!("{error:#}"),
                "plugin job recovery tick failed; the next sweep retries"
            ),
        }
    }
    Ok(ticked)
}

/// One tick of the row; `true` when it touched the row.
async fn tick(
    driver: &Arc<JobDriver>,
    access: &ConfigAccess,
    actor: &identity::Did,
    row_doc_id: &str,
    request_doc_id: &str,
    pin: &JobPin,
) -> Result<bool> {
    let in_flight = driver.is_stepping(row_doc_id);
    let (_, facts) = facts_of(driver, access, row_doc_id, request_doc_id, pin, in_flight).await?;
    match tick_action(&facts) {
        TickAction::Untouched => Ok(false),
        TickAction::Kill(KillCause::FailClosed(Refusal::Stalled)) => {
            kill_at_rest(driver, access, actor, row_doc_id, request_doc_id, pin).await
        }
        TickAction::Kill(cause) => {
            kill_row(access, row_doc_id, cause).await?;
            Ok(true)
        }
        TickAction::Step => {
            if let Some(outcome) = driver.step_now(row_doc_id, actor).await {
                if outcome? == StepOutcome::Committed {
                    kill_at_rest(driver, access, actor, row_doc_id, request_doc_id, pin).await?;
                }
            }
            Ok(true)
        }
    }
}

/// Kills the row if facts re-read while no step of it can run still say so;
/// `true` when it killed. A step's effects are not visible until it commits,
/// so a row read while a step is in flight, or across that commit, can look
/// stalled; one in flight is left to its step and the next sweep. The
/// deadline and availability kills need no hold: no step changes their facts.
async fn kill_at_rest(
    driver: &Arc<JobDriver>,
    access: &ConfigAccess,
    actor: &identity::Did,
    row_doc_id: &str,
    request_doc_id: &str,
    pin: &JobPin,
) -> Result<bool> {
    driver
        .hold_steps(row_doc_id, actor, async {
            let (_, facts) =
                facts_of(driver, access, row_doc_id, request_doc_id, pin, false).await?;
            let TickAction::Kill(cause) = tick_action(&facts) else {
                return Ok(false);
            };
            kill_row(access, row_doc_id, cause).await?;
            Ok(true)
        })
        .await
        .unwrap_or(Ok(false))
}

async fn kill_row(access: &ConfigAccess, row_doc_id: &str, cause: KillCause) -> Result<()> {
    let mut lifecycle = load_lifecycle(access, row_doc_id).await?;
    kill(access, &mut lifecycle, cause).await?;
    Ok(())
}

/// The row and its recovery facts as the stored state shows them now. A step
/// leaves `step_new` 0 in a stored row: its fresh spawns and messages are live
/// at its commit, so a row with nothing live and every terminal observed
/// added nothing. Adoption writes progress revision 1 and every committed
/// step raises it, so a row still at 1 has not stepped since adoption.
async fn facts_of(
    driver: &JobDriver,
    access: &ConfigAccess,
    row_doc_id: &str,
    request_doc_id: &str,
    pin: &JobPin,
    in_flight: bool,
) -> Result<(StepRow, RecoveryFacts)> {
    let runtime = driver.runtime();
    let row = read_step_row(access, row_doc_id).await?;
    let progress_revision = read_progress(access, row_doc_id)
        .await?
        .map_or(0, |progress| progress.revision);
    let lifecycle = load_lifecycle(access, row_doc_id).await?;
    let session_stopped = gents_session::session::session_is_stopped(
        &runtime.node,
        lifecycle.actor(),
        lifecycle.node_did(),
        lifecycle.session_id(),
        lifecycle.requester_did(),
    )
    .await?;
    let now_millis = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    let deadline_expired = pin.adopted_at + pin.ceiling_at_pin.max_wall_secs * 1000 <= now_millis;
    let available = if session_stopped {
        Err(Refusal::NotAvailable)
    } else if deadline_expired {
        Ok(())
    } else {
        let caller = load_agent_request_by_doc_id_with_access(access, request_doc_id)
            .await?
            .with_context(|| {
                format!("the caller request of job row {row_doc_id} does not exist")
            })?;
        let settings = live_job_settings(runtime, &caller, &pin.plugin_ref).await?;
        let observed = match parse_coordinate(&pin.plugin_ref) {
            Ok((namespace, name)) => match runtime.plugins.read_published(namespace, name) {
                Ok(record) => Some(record),
                Err(error) if error.is_busy() => return Err(error.into()),
                Err(_) => None,
            },
            Err(_) => None,
        };
        match observed {
            Some((installed, _guard))
                if settings.is_some() && engine_guard(&runtime.home, &installed).is_ok() =>
            {
                if installed.digest == pin.engine_digest {
                    Ok(())
                } else {
                    Err(Refusal::EngineChanged)
                }
            }
            _ => Err(Refusal::NotAvailable),
        }
    };
    let facts = facts_from_durable_read(
        &row,
        lifecycle.is_running(),
        pin,
        DurableRead {
            session_stopped,
            now_millis,
            available,
            progress_revision,
            in_flight,
        },
    );
    Ok((row, facts))
}

/// Observer arm: a request that reached a durable terminal may be a child of
/// a local running job row, which it names through
/// `caused_by_parent_tool_call_doc_id`; that row's driver is kicked. The step
/// the kick runs, never this arm, decides whether the row settles.
pub async fn wake_jobs_after_request_update(
    access: &ConfigAccess,
    driver: &JobDriver,
    request_doc_id: &str,
) -> Result<()> {
    let actor = access
        .actor_did()
        .context("job wake requires a selected agent")?;
    let response = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        let rendered = Query::select(
            Selection::new()
                .field(fields::LIFECYCLE_STATE)
                .field(fields::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID),
        )
        .filter(Filter::eq(fields::DOC_ID, request_doc_id))
        .limit(1)
        .render();
        access.read(&rendered).await?
    };
    let Some(request) = response.pointer("/data/AgentRequest/0") else {
        return Ok(());
    };
    let terminal = RequestLifecycleState::is_terminal_str(
        request.get("lifecycle_state").and_then(Value::as_str),
    );
    let Some(row_doc_id) = request
        .get("caused_by_parent_tool_call_doc_id")
        .and_then(Value::as_str)
        .filter(|row| terminal && !row.is_empty())
    else {
        return Ok(());
    };
    // Embedded nodes carry an identity; a replicated row of another node is
    // not this runtime's to drive.
    let response = {
        use gents_protocol::document_query::{
            fields::agent_tool_call as fields, Filter, Query, Selection,
        };
        let mut query = Query::select(Selection::new().field(fields::JOB_PIN))
            .filter(Filter::eq(fields::DOC_ID, row_doc_id))
            .filter(Filter::eq(fields::LIFECYCLE_STATE, "running"));
        if let Some(did) = driver.runtime().node.node_identity_did() {
            query = query.filter(Filter::eq(fields::NODE_DID, did));
        }
        let rendered = query.limit(1).render();
        access.read(&rendered).await?
    };
    let is_job = response
        .pointer("/data/AgentToolCall/0/job_pin")
        .is_some_and(|pin| !pin.is_null());
    if is_job {
        driver.kick(row_doc_id, &identity::Did::new(actor)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::background::job::driver::tests::{
        idle, start_running, stepper, write_step_tools, Stepper,
    };
    use crate::background::job::driver::StepOutcome;
    use crate::background::job::input::tests::{node_did, request_as, ChildRequest};
    use crate::background::job::records::read_pin;
    use gents_protocol::job::keys::{job_session_id, job_spawn_key};
    use gents_protocol::job::JobState;

    /// A request named `request_id` that `row` caused, in `state`, and its doc id.
    async fn child(
        step: &Stepper,
        row: &str,
        request_id: &str,
        state: &str,
        terminalized_at: Option<&str>,
    ) -> String {
        request_as(
            &step.job.access,
            &ChildRequest {
                chain: row,
                request_id,
                session_id: &job_session_id(row, request_id, 0),
                retry_key: &job_spawn_key(row, request_id, 0),
                agent_did: "a",
                state,
                title: Some("Alpha"),
                created_at: "2026-01-01T00:00:00Z",
                terminalized_at,
            },
        )
        .await;
        step.job
            .access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ _docID }} }}"#
            ))
            .await
            .unwrap()["data"]["AgentRequest"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn terminal_child(step: &Stepper, row: &str, request_id: &str) -> String {
        child(
            step,
            row,
            request_id,
            "failed",
            Some("2026-01-01T00:01:00Z"),
        )
        .await
    }

    /// A second running job row of the fixture's plugin.
    async fn other_job_row(step: &mut Stepper) -> String {
        let row = step
            .job
            .row("workflow", "call-2", json!({"argv": ["run"]}))
            .await;
        let pin = step.job.pin(&row, None);
        step.job.write_pin(&row, &pin).await;
        step.job.write_progress(&row, JobState::Running, 1).await;
        start_running(&step.job, &row).await;
        row
    }

    fn driver_of(step: &Stepper) -> Arc<JobDriver> {
        JobDriver::new(step.job.runtime.clone())
    }

    /// Waits until the kicked row's step has observed `count` terminal children.
    async fn observed(step: &Stepper, row: &str, count: u32) {
        gents_store::test_support::read_when_changed(
            &step.job.access,
            "AgentToolCall",
            "observed_terminal_children",
            async || {
                let observed = step.progress(row).await.observed_terminal_children;
                if observed >= count {
                    Ok(())
                } else {
                    Err(observed)
                }
            },
        )
        .await;
    }

    #[nuclei::test]
    async fn terminal_child_request_kicks_exactly_its_job_row() {
        let mut step = stepper(json!({"effects": {}})).await;
        let other = other_job_row(&mut step).await;
        let request = terminal_child(&step, &step.row, "child-1").await;
        terminal_child(&step, &other, "child-2").await;
        let driver = driver_of(&step);
        wake_jobs_after_request_update(&step.job.access, &driver, &request)
            .await
            .unwrap();
        observed(&step, &step.row, 1).await;
        idle(&driver).await;
        assert!(!driver.kicked.lock().unwrap().contains(&other));
        assert_eq!(step.progress(&other).await.observed_terminal_children, 0);
        assert_eq!(step.progress(&other).await.revision, 1);
        step.close().await;
    }

    #[nuclei::test]
    async fn wake_arm_never_settles_a_job_row() {
        let step = stepper(json!({"effects": {}})).await;
        let request = terminal_child(&step, &step.row, "child-1").await;
        let driver = driver_of(&step);
        wake_jobs_after_request_update(&step.job.access, &driver, &request)
            .await
            .unwrap();
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "running");
        observed(&step, &step.row, 1).await;
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "running");
        step.close().await;
    }

    #[nuclei::test]
    async fn non_job_row_and_non_terminal_update_kick_nothing() {
        let mut step = stepper(json!({"effects": {}})).await;
        let native = step.job.row("bash", "call-3", json!({})).await;
        start_running(&step.job, &native).await;
        let driver = driver_of(&step);
        let pending = child(&step, &step.row, "child-1", "processing", None).await;
        let of_native = terminal_child(&step, &native, "child-2").await;
        let unparented = step
            .job
            .access
            .execute(r#"{ AgentRequest(filter: { request_id: { _eq: "request-1" } }) { _docID } }"#)
            .await
            .unwrap()["data"]["AgentRequest"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        for request in [
            pending.as_str(),
            of_native.as_str(),
            unparented.as_str(),
            "no-such-doc",
        ] {
            wake_jobs_after_request_update(&step.job.access, &driver, request)
                .await
                .unwrap();
        }
        idle(&driver).await;
        assert!(driver.kicked.lock().unwrap().is_empty());
        let progress = step.progress(&step.row).await;
        assert_eq!(
            (progress.revision, progress.observed_terminal_children),
            (1, 0)
        );
        step.close().await;
    }

    fn now_ms() -> u64 {
        u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap()
    }

    /// A running job row beside `step`'s, pinned like it but adopted at
    /// `adopted_at` and on `engine_digest` (the installed engine's when `None`).
    async fn pinned_row(
        step: &mut Stepper,
        call_id: &str,
        adopted_at: u64,
        engine_digest: Option<&str>,
    ) -> String {
        let base = read_pin(&step.job.access, &step.row)
            .await
            .unwrap()
            .unwrap();
        let row = step
            .job
            .row("workflow", call_id, json!({"argv": ["run"]}))
            .await;
        let pin = JobPin {
            chain_root_doc_id: row.clone(),
            handle: format!("handle-{row}"),
            adopted_at,
            engine_digest: engine_digest.map_or(base.engine_digest.clone(), str::to_owned),
            ..base
        };
        step.job.write_pin(&row, &pin).await;
        step.job.write_progress(&row, JobState::Running, 1).await;
        start_running(&step.job, &row).await;
        row
    }

    /// What a re-driven step's fresh spawn leaves behind: the job fixture
    /// holds no signing identity, so a step cannot stage a session message,
    /// and the row is given the live child the spawn would have opened.
    async fn fresh_spawn(step: &Stepper, row: &str, request_id: &str) {
        child(step, row, request_id, "processing", None).await;
    }

    #[nuclei::test]
    async fn deadline_expired_row_ends_timed_out() {
        let mut step = stepper(json!({"effects": {}})).await;
        let expired = pinned_row(&mut step, "call-2", 1, None).await;
        let driver = driver_of(&step);
        redrive_running_jobs(
            &driver,
            &crate::background::job::input::tests::agent_actor(),
        )
        .await
        .unwrap();
        assert_eq!(step.row_json(&expired).await["lifecycle_state"], "timedOut");
        assert_eq!(step.output(&expired).await["code"], "plugin_job_timed_out");
        step.close().await;
    }

    #[nuclei::test]
    async fn row_with_a_vanished_ceiling_or_changed_engine_fails_closed() {
        let mut step = stepper(json!({"effects": {}})).await;
        let driver = driver_of(&step);
        let changed = pinned_row(&mut step, "call-2", now_ms(), Some("sha256:other")).await;
        redrive_running_jobs(
            &driver,
            &crate::background::job::input::tests::agent_actor(),
        )
        .await
        .unwrap();
        assert_eq!(step.row_json(&changed).await["lifecycle_state"], "failed");
        assert_eq!(
            step.output(&changed).await["code"],
            "plugin_job_engine_changed"
        );
        let vanished = pinned_row(&mut step, "call-3", now_ms(), None).await;
        write_step_tools(&step.job, None).await;
        redrive_running_jobs(
            &driver,
            &crate::background::job::input::tests::agent_actor(),
        )
        .await
        .unwrap();
        assert_eq!(step.row_json(&vanished).await["lifecycle_state"], "failed");
        assert_eq!(
            step.output(&vanished).await["code"],
            "plugin_job_not_available"
        );
        assert_eq!(step.progress(&vanished).await.revision, 2);
        step.close().await;
    }

    #[nuclei::test]
    async fn row_with_an_unobserved_terminal_child_is_restepped() {
        let step = stepper(json!({"effects": {}})).await;
        terminal_child(&step, &step.row, "child-1").await;
        fresh_spawn(&step, &step.row, "live-1").await;
        let driver = driver_of(&step);
        assert_eq!(
            redrive_running_jobs(
                &driver,
                &crate::background::job::input::tests::agent_actor()
            )
            .await
            .unwrap(),
            1
        );
        let progress = step.progress(&step.row).await;
        assert_eq!(
            (progress.revision, progress.observed_terminal_children),
            (2, 1)
        );
        step.close().await;
    }

    #[nuclei::test]
    async fn restart_mid_child_keeps_the_row_running_and_never_process_lost() {
        let step = stepper(json!({"effects": {}})).await;
        child(&step, &step.row, "child-1", "processing", None).await;
        let driver = driver_of(&step);
        assert_eq!(
            redrive_running_jobs(
                &driver,
                &crate::background::job::input::tests::agent_actor()
            )
            .await
            .unwrap(),
            0
        );
        let registry =
            crate::call::hook::background_executions::BackgroundExecutionRegistry::default();
        let identities = [crate::background::job::input::tests::agent_identity().clone()];
        let _ = crate::call::periodic_recovery::run_request_lease_recovery_sweep_with_identities(
            &step.job.node,
            node_did(),
            &identities,
        )
        .await;
        let _ =
            crate::call::periodic_recovery::run_periodic_sibling_recovery_sweeps_with_identities(
                &step.job.node,
                node_did(),
                &identities,
                &registry,
                &gents_session::session::message::NoSessionMessageGoals,
            )
            .await;
        idle(&driver).await;
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "running");
        assert_eq!(step.progress(&step.row).await.revision, 1);
        step.close().await;
    }

    #[nuclei::test]
    async fn at_rest_row_with_nothing_live_or_unobserved_fails_closed_stalled() {
        let step = stepper(json!({"effects": {}})).await;
        let driver = driver_of(&step);
        assert_eq!(
            redrive_running_jobs(
                &driver,
                &crate::background::job::input::tests::agent_actor()
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "failed");
        assert_eq!(step.output(&step.row).await["code"], "plugin_job_stalled");
        let progress = step.progress(&step.row).await;
        assert_eq!(progress.revision, 2, "the stall stamp is the only write");
        assert_eq!(progress.state, JobState::Failed);
        assert!(
            progress.last_event.contains("stopped making progress"),
            "{progress:?}"
        );
        step.close().await;
    }

    #[nuclei::test]
    async fn restepped_row_whose_step_has_no_new_effects_fails_closed_stalled() {
        let step = stepper(json!({"effects": {}})).await;
        terminal_child(&step, &step.row, "child-1").await;
        let driver = driver_of(&step);
        assert_eq!(
            redrive_running_jobs(
                &driver,
                &crate::background::job::input::tests::agent_actor()
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "failed");
        assert_eq!(step.output(&step.row).await["code"], "plugin_job_stalled");
        assert_eq!(step.progress(&step.row).await.revision, 3);
        step.close().await;
    }

    #[nuclei::test]
    async fn restepped_row_whose_step_spawns_keeps_running() {
        let step = stepper(json!({"effects": {}})).await;
        terminal_child(&step, &step.row, "child-1").await;
        fresh_spawn(&step, &step.row, "live-1").await;
        let driver = driver_of(&step);
        redrive_running_jobs(
            &driver,
            &crate::background::job::input::tests::agent_actor(),
        )
        .await
        .unwrap();
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "running");
        idle(&driver).await;
        assert_eq!(step.progress(&step.row).await.revision, 2);
        step.close().await;
    }

    /// A row a resume just adopted: its chain's one child is terminal and was
    /// observed before the resume, nothing is live, and no step has committed
    /// since its adoption (progress revision 1).
    async fn resumed_row(step: &mut Stepper) -> String {
        let row = step
            .job
            .row("workflow", "call-2", json!({"argv": ["resume", "flow"]}))
            .await;
        let base = read_pin(&step.job.access, &step.row)
            .await
            .unwrap()
            .unwrap();
        let pin = JobPin {
            chain_root_doc_id: row.clone(),
            resume_of: Some(step.row.clone()),
            adopted_at: now_ms(),
            ..base
        };
        step.job.write_pin(&row, &pin).await;
        terminal_child(step, &row, "child-1").await;
        step.job
            .write_progress_observed(&row, JobState::Running, 1, 1)
            .await;
        start_running(&step.job, &row).await;
        row
    }

    #[nuclei::test]
    async fn resumed_row_before_its_first_step_is_stepped_not_killed_stalled() {
        let mut step =
            stepper(json!({"suspend": {"kind": "await_user", "message": "which one?"}})).await;
        let resumed = resumed_row(&mut step).await;
        let driver = driver_of(&step);
        redrive_running_jobs(
            &driver,
            &crate::background::job::input::tests::agent_actor(),
        )
        .await
        .unwrap();
        assert_eq!(
            step.row_json(&resumed).await["lifecycle_state"],
            "completed",
            "{}",
            step.output(&resumed).await
        );
        assert_eq!(step.output(&resumed).await["status"], "awaiting_user");
        step.close().await;
    }

    #[nuclei::test]
    async fn a_row_whose_step_is_in_flight_is_not_killed_stalled() {
        let step = stepper(json!({"effects": {}})).await;
        terminal_child(&step, &step.row, "child-1").await;
        let driver = driver_of(&step);
        let stepped = driver
            .step_now(
                &step.row,
                &crate::background::job::input::tests::agent_actor(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stepped, StepOutcome::Committed);
        // The stored row reads as stalled while a step that has not yet
        // committed its effects holds it.
        let swept = driver
            .hold_steps(
                &step.row,
                &crate::background::job::input::tests::agent_actor(),
                redrive_running_jobs(
                    &driver,
                    &crate::background::job::input::tests::agent_actor(),
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(swept, 0);
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "running");
        assert_eq!(
            redrive_running_jobs(
                &driver,
                &crate::background::job::input::tests::agent_actor()
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(step.output(&step.row).await["code"], "plugin_job_stalled");
        step.close().await;
    }

    #[nuclei::test]
    async fn a_step_in_flight_does_not_delay_the_deadline_kill() {
        let mut step = stepper(json!({"effects": {}})).await;
        let expired = pinned_row(&mut step, "call-2", 1, None).await;
        let driver = driver_of(&step);
        driver
            .hold_steps(
                &expired,
                &crate::background::job::input::tests::agent_actor(),
                redrive_running_jobs(
                    &driver,
                    &crate::background::job::input::tests::agent_actor(),
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(step.row_json(&expired).await["lifecycle_state"], "timedOut");
        step.close().await;
    }

    #[nuclei::test]
    async fn a_stall_kill_rereads_the_facts_before_it_kills() {
        let step = stepper(json!({"effects": {}})).await;
        fresh_spawn(&step, &step.row, "live-1").await;
        let driver = driver_of(&step);
        let pin = read_pin(&step.job.access, &step.row)
            .await
            .unwrap()
            .unwrap();
        let stored = step
            .job
            .access
            .execute(&format!(
                r#"{{ AgentToolCall(docID: "{}") {{ request_doc_id }} }}"#,
                escape_graphql_string(&step.row)
            ))
            .await
            .unwrap();
        let request_doc_id = stored["data"]["AgentToolCall"][0]["request_doc_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let killed = kill_at_rest(
            &driver,
            &step.job.access,
            &crate::background::job::input::tests::agent_actor(),
            &step.row,
            &request_doc_id,
            &pin,
        )
        .await
        .unwrap();
        assert!(!killed, "the re-read shows a live child");
        assert_eq!(step.row_json(&step.row).await["lifecycle_state"], "running");
        step.close().await;
    }

    #[nuclei::test]
    async fn one_tick_steps_each_row_at_most_once() {
        let mut step = stepper(json!({"effects": {}})).await;
        let other = pinned_row(&mut step, "call-2", now_ms(), None).await;
        terminal_child(&step, &step.row, "child-1").await;
        fresh_spawn(&step, &step.row, "live-1").await;
        terminal_child(&step, &other, "child-2").await;
        fresh_spawn(&step, &other, "live-2").await;
        let driver = driver_of(&step);
        assert_eq!(
            redrive_running_jobs(
                &driver,
                &crate::background::job::input::tests::agent_actor()
            )
            .await
            .unwrap(),
            2
        );
        idle(&driver).await;
        for row in [&step.row, &other] {
            assert_eq!(step.row_json(row).await["lifecycle_state"], "running");
            assert_eq!(step.progress(row).await.revision, 2);
        }
        let busy = pinned_row(&mut step, "call-3", now_ms(), None).await;
        fresh_spawn(&step, &busy, "live-3").await;
        let actor = crate::background::job::input::tests::agent_actor();
        let (first, second) = nuclei::join!(
            driver.step_now(&busy, &actor),
            driver.step_now(&busy, &actor)
        );
        assert!(matches!(first, Some(Ok(StepOutcome::Committed))));
        assert!(second.is_none());
        observed_revision(&step, &busy, 3).await;
        idle(&driver).await;
        assert_eq!(step.progress(&busy).await.revision, 3);
        step.close().await;
    }

    /// Waits until the row's progress reaches `revision`.
    async fn observed_revision(step: &Stepper, row: &str, revision: u64) {
        gents_store::test_support::read_when_changed(
            &step.job.access,
            "AgentToolCall",
            "job progress revision",
            async || {
                let current = step.progress(row).await.revision;
                if current >= revision {
                    Ok(())
                } else {
                    Err(current)
                }
            },
        )
        .await;
    }
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn plugin_job_step_invocation_matches_lean() {
        gents_lean_vocab::families::recovery_plugin_job_step_invocation_allowed::replay(|i| {
            step_invocation_allowed(i.row_running, i.session_stopped)
        });
    }
}
