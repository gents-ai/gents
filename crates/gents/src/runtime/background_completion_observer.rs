use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;

use gents_store::agent_identity_watch::AgentIdentityWatch;

const AGENT_REQUEST_COLLECTION: &str = "AgentRequest";
const SLOW_SWEEP_EVERY_TICKS: u64 = 6;
const REQUEST_LEASE_REPAIR_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) async fn run_background_completion_observer(
    node: Arc<EmbeddedNode>,
    local_did: String,
    background_executions: gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
    job_driver: Arc<gents_toolcalls::background::job::driver::JobDriver>,
    agents: Box<dyn AgentIdentityWatch>,
    cancel: CancellationToken,
) -> Result<()> {
    let agents: Arc<dyn AgentIdentityWatch> = Arc::from(agents);
    let mut observer = BackgroundCompletionObserver::new(
        node.clone(),
        local_did.clone(),
        background_executions,
        job_driver,
        agents.clone(),
        cancel.clone(),
    )?;
    run_isolated_recovery_lanes(
        run_request_lease_repair_lane(
            node,
            local_did,
            agents,
            REQUEST_LEASE_REPAIR_INTERVAL,
            cancel,
            None,
        ),
        observer.run(),
    )
    .await
}

async fn run_isolated_recovery_lanes<Lease, Siblings>(
    lease_lane: Lease,
    sibling_lane: Siblings,
) -> Result<()>
where
    Lease: std::future::Future<Output = Result<()>>,
    Siblings: std::future::Future<Output = Result<()>>,
{
    futures::future::try_join(lease_lane, sibling_lane)
        .await
        .map(|((), ())| ())
}

async fn run_request_lease_repair_lane(
    node: Arc<EmbeddedNode>,
    local_did: String,
    agents: Arc<dyn AgentIdentityWatch>,
    interval: Duration,
    cancel: CancellationToken,
    mut initial_pass_done: Option<nuclei::sync::oneshot::Sender<()>>,
) -> Result<()> {
    run_request_lease_repair_once(&node, &local_did, agents.as_ref()).await;
    if let Some(done) = initial_pass_done.take() {
        let _ = done.send(());
    }
    let mut tick = nuclei::time::interval(interval);
    tick.reset();
    loop {
        nuclei::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            _ = tick.tick() => {
                run_request_lease_repair_once(&node, &local_did, agents.as_ref()).await;
                tick.reset();
            }
        }
    }
}

async fn run_request_lease_repair_once(
    node: &Arc<EmbeddedNode>,
    local_did: &str,
    agents: &dyn AgentIdentityWatch,
) {
    let identities = match agents.watcher_identities() {
        Ok(identities) => identities,
        Err(error) => {
            tracing::warn!(%error, "request-lease repair lane could not read agent identities; retrying next tick");
            return;
        }
    };
    if let Some(run) =
        gents_toolcalls::call::periodic_recovery::run_request_lease_recovery_sweep_with_identities(
            node,
            local_did,
            &identities,
        )
        .await
    {
        if !run.is_noop() {
            tracing::debug!(
                sweep_ids = ?run.metadata.sweep_ids,
                rust_function = run.metadata.rust_function,
                outcome = ?run.outcome,
                "request-lease recovery sweep applied"
            );
        }
    }
}

struct BackgroundCompletionObserver {
    node: Arc<EmbeddedNode>,
    local_did: String,
    background_executions:
        gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
    job_driver: Arc<gents_toolcalls::background::job::driver::JobDriver>,
    agents: Arc<dyn AgentIdentityWatch>,
    cancel: CancellationToken,
    subscription: gents_store::subscription_source::ChangeSubscription,
    mailbox_cursor: Option<String>,
    ticks_since_slow_sweep: u64,
    relationship_sweep_needed: bool,
    wake_redrive_needed: bool,
    last_watched_agents: Vec<String>,
}

impl BackgroundCompletionObserver {
    fn new(
        node: Arc<EmbeddedNode>,
        local_did: String,
        background_executions: gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
        job_driver: Arc<gents_toolcalls::background::job::driver::JobDriver>,
        agents: Arc<dyn AgentIdentityWatch>,
        cancel: CancellationToken,
    ) -> Result<Self> {
        let subscription = gents_store::subscription_source::subscribe_collections(
            &node,
            [AGENT_REQUEST_COLLECTION],
        )?;
        Ok(Self {
            node,
            local_did,
            background_executions,
            job_driver,
            agents,
            cancel,
            subscription,
            mailbox_cursor: None,
            ticks_since_slow_sweep: 0,
            relationship_sweep_needed: true,
            wake_redrive_needed: true,
            last_watched_agents: Vec::new(),
        })
    }

    async fn run(&mut self) -> Result<()> {
        self.run_reconcilers(true).await?;
        let mut reconciler_tick = nuclei::time::interval(Duration::from_secs(5));
        reconciler_tick.reset();
        loop {
            let batch = nuclei::select! {
                biased;
                _ = self.cancel.cancelled() => return Ok(()),
                _ = reconciler_tick.tick() => {
                    self.ticks_since_slow_sweep = self.ticks_since_slow_sweep.saturating_add(1);
                    let slow_due = self.ticks_since_slow_sweep >= SLOW_SWEEP_EVERY_TICKS;
                    self.run_reconcilers(slow_due).await?;
                    // Slow sweeps must leave time to drain changes rather than
                    // repeatedly winning this biased select with overdue ticks.
                    reconciler_tick.reset();
                    continue;
                }
                batch = self.subscription.recv() => {
                    match batch {
                        Some(batch) => batch,
                        None => anyhow::bail!("background completion subscription channel closed"),
                    }
                }
            };

            if batch.resync_required {
                if gents_store::subscription_source::overflowed(&batch) {
                    tracing::warn!(
                        updates = batch.updates,
                        "background completion observer change capacity exceeded; running the recovery sweeps"
                    );
                }
                self.relationship_sweep_needed = true;
                self.wake_redrive_needed = true;
                self.run_reconcilers(true).await?;
                reconciler_tick.reset();
                continue;
            }

            let mut doc_ids = batch
                .changes
                .into_iter()
                .map(|change| change.doc_id)
                .filter(|doc_id| !doc_id.is_empty())
                .collect::<Vec<_>>();
            doc_ids.sort();
            doc_ids.dedup();
            if doc_ids.is_empty() {
                continue;
            }
            self.wake_redrive_needed = true;
            for (actor, access) in self.selected_agents() {
                let terminal_parent_docs = match terminal_requests_with_parent_tool_call(
                    &access, &doc_ids,
                )
                .await
                {
                    Ok(docs) => docs,
                    Err(error) => {
                        tracing::warn!(agent_did = %actor, %error, "background completion request filter failed; the periodic scan retries");
                        continue;
                    }
                };
                for doc_id in terminal_parent_docs {
                    if let Err(error) =
                        gents_toolcalls::background::completion::settle_rows_after_request_update(
                            &self.node,
                            &access,
                            &gents_observe::goal::session_message::SessionGoals,
                            &self.local_did,
                            &doc_id,
                        )
                        .await
                    {
                        tracing::warn!(request_doc_id = %doc_id, agent_did = %actor, %error, "session-message settlement failed; the periodic scan retries");
                    }
                    if let Err(error) =
                        gents_toolcalls::background::job::recovery::wake_jobs_after_request_update(
                            &access,
                            &self.job_driver,
                            &doc_id,
                        )
                        .await
                    {
                        tracing::warn!(
                            request_doc_id = %doc_id,
                            agent_did = %actor,
                            error = %format!("{error:#}"),
                            "job wake from a request update failed"
                        );
                    }
                }
            }
        }
    }

    async fn run_reconcilers(&mut self, slow_sweep_due: bool) -> Result<()> {
        let identities = self.agents.watcher_identities()?;
        let mut watched_dids: Vec<String> = identities
            .iter()
            .map(|identity| identity.did().to_owned())
            .collect();
        watched_dids.sort();
        let agents_changed = watched_dids != self.last_watched_agents;
        if agents_changed {
            self.last_watched_agents = watched_dids;
            self.relationship_sweep_needed = true;
            self.wake_redrive_needed = true;
        }
        if slow_sweep_due {
            self.ticks_since_slow_sweep = 0;
        }
        let pass_started = std::time::Instant::now();
        let mut slowest: Option<(&'static str, Duration)> = None;
        let mut record_step = |name: &'static str, elapsed: Duration| {
            if slowest.is_none_or(|(_, prev)| elapsed > prev) {
                slowest = Some((name, elapsed));
            }
        };
        let (mailbox_result, mailbox_elapsed) =
            gents_toolcalls::call::periodic_recovery::observe_named_recovery_sweep(
                "mailbox::sweep_open_mailbox_items",
                &["mailbox_sweep_open_items"],
                gents_session::session::mailbox::sweep_open_mailbox_items(
                    &self.node,
                    &self.local_did,
                    &identities,
                    self.mailbox_cursor.as_deref(),
                ),
            )
            .await;
        record_step("mailbox::sweep_open_mailbox_items", mailbox_elapsed);
        match mailbox_result {
            Ok(page) => {
                self.mailbox_cursor = page.next_cursor;
                let mailbox = page.report;
                if mailbox.acted > 0
                    || mailbox.expired > 0
                    || mailbox.skipped_unsupported > 0
                    || mailbox.skipped_errors > 0
                {
                    tracing::debug!(?mailbox, "mailbox close sweep applied");
                }
            }
            Err(error) => {
                // A failed read/transition must leave rows open and retry on
                // the next ordinary reconciler tick; it must not take down
                // the other background reconcilers.
                tracing::warn!(%error, "mailbox close sweep failed; will retry");
            }
        }
        let sibling_started = std::time::Instant::now();
        for run in
            gents_toolcalls::call::periodic_recovery::run_periodic_sibling_recovery_sweeps_with_identities(
                &self.node,
                &self.local_did,
                &identities,
                &self.background_executions,
                &gents_observe::goal::session_message::SessionGoals,
            )
            .await
        {
            if !run.is_noop() {
                tracing::debug!(
                    sweep_ids = ?run.metadata.sweep_ids,
                    rust_function = run.metadata.rust_function,
                    outcome = ?run.outcome,
                    "periodic recovery sweep applied"
                );
            }
        }
        record_step(
            "periodic_sibling_recovery_sweeps",
            sibling_started.elapsed(),
        );
        let run_relationships = slow_sweep_due || self.relationship_sweep_needed;
        let mut relationship_retry = false;
        for (actor, access) in self.selected_agents() {
            if run_relationships {
                let (result, elapsed) =
                    gents_toolcalls::call::periodic_recovery::observe_named_recovery_sweep(
                        "session::recover_agent_session_relationships",
                        &["session_relationship_recovery"],
                        gents_session::session::recover_agent_session_relationships_with_access(
                            &access,
                            &self.local_did,
                            &actor,
                        ),
                    )
                    .await;
                record_step("session::recover_agent_session_relationships", elapsed);
                match result {
                    Ok(repaired) => relationship_retry |= repaired > 0,
                    Err(error) => {
                        relationship_retry = true;
                        tracing::warn!(agent_did = %actor, %error, "session relationship recovery failed; will retry");
                    }
                }
                let (result, elapsed) =
                    gents_toolcalls::call::periodic_recovery::observe_named_recovery_sweep(
                        "session_children::recover_agent_session_child_relationships",
                        &["session_child_relationship_recovery"],
                        gents_store::config_client::session_children::recover_agent_session_child_relationships_with_access(
                            &access,
                            &self.local_did,
                            &actor,
                        ),
                    )
                    .await;
                record_step(
                    "session_children::recover_agent_session_child_relationships",
                    elapsed,
                );
                match result {
                    Ok(repaired) => relationship_retry |= repaired > 0,
                    Err(error) => {
                        relationship_retry = true;
                        tracing::warn!(agent_did = %actor, %error, "session child relationship recovery failed; will retry");
                    }
                }
            }
            let (result, elapsed) =
                gents_toolcalls::call::periodic_recovery::observe_named_recovery_sweep(
                    "plugin_job::recovery::redrive_running_jobs",
                    &["tool_call_lifecycle_recover_plugin_job_rows"],
                    gents_toolcalls::background::job::recovery::redrive_running_jobs(
                        &self.job_driver,
                        &actor,
                    ),
                )
                .await;
            record_step("plugin_job::recovery::redrive_running_jobs", elapsed);
            match result {
                Ok(0) => {}
                Ok(ticked) => {
                    tracing::debug!(ticked, "plugin job recovery sweep ticked running jobs")
                }
                Err(error) => {
                    tracing::warn!(agent_did = %actor, error = %format!("{error:#}"), "plugin job recovery sweep failed; will retry");
                }
            }
        }
        if run_relationships {
            self.relationship_sweep_needed = relationship_retry;
        }
        if slow_sweep_due || self.wake_redrive_needed {
            let (wake_redrive, elapsed) =
                gents_toolcalls::call::periodic_recovery::observe_named_recovery_sweep(
                    "RequestLifecycle::redrive_failed_background_wakeups",
                    &["request_lifecycle_redrive_failed_background_wakeups"],
                    gents_session::request::lifecycle::RequestLifecycle::redrive_failed_background_wakeups_with_identities(
                        &self.node,
                        &self.local_did,
                        &identities,
                    ),
                )
                .await;
            record_step(
                "RequestLifecycle::redrive_failed_background_wakeups",
                elapsed,
            );
            let wake_redrive = wake_redrive?;
            self.wake_redrive_needed = wake_redrive.deferred > 0
                || wake_redrive.failed > 0
                || wake_redrive.redriven > 0
                || wake_redrive.has_more_eligible;
            if !wake_redrive.is_noop() {
                tracing::debug!(
                    redriven = wake_redrive.redriven,
                    deferred = wake_redrive.deferred,
                    already_redriven = wake_redrive.already_redriven,
                    coalesced = wake_redrive.coalesced,
                    ineligible = wake_redrive.ineligible,
                    failed = wake_redrive.failed,
                    scanned = wake_redrive.scanned,
                    "redrove failed background-completion wakes"
                );
            }
        }
        let pass_elapsed = pass_started.elapsed();
        if pass_elapsed >= gents_toolcalls::call::periodic_recovery::SLOW_SWEEP_WARN_THRESHOLD {
            let (holding_sweep, holding_elapsed_ms) = slowest.map_or(("none", 0), |(name, d)| {
                (name, u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            });
            tracing::warn!(
                pass_elapsed_ms = u64::try_from(pass_elapsed.as_millis()).unwrap_or(u64::MAX),
                holding_sweep,
                holding_elapsed_ms,
                "background completion observer reconciler pass took unusually long"
            );
        }
        Ok(())
    }

    fn selected_agents(&self) -> Vec<(identity::Did, gents_store::config_client::ConfigAccess)> {
        let identities = match self.agents.watcher_identities() {
            Ok(identities) => identities,
            Err(error) => {
                tracing::warn!(%error, "agent recovery identities are inconsistent");
                return Vec::new();
            }
        };
        identities.into_iter().filter_map(|identity| {
            let did = identity.did();
            if did == self.local_did {
                tracing::error!(agent_did = %did, "runtime identity cannot execute agent work");
                return None;
            }
            let result = identity::Did::new(did).map_err(anyhow::Error::from).and_then(|actor| {
                let access = gents_store::config_client::ConfigAccess::local_managed_agent(self.node.clone(), actor.clone(), identity.as_ref())?;
                Ok((actor, access))
            });
            match result {
                Ok(selected) => Some(selected),
                Err(error) => { tracing::warn!(agent_did = %did, %error, "agent recovery signer is invalid"); None }
            }
        }).collect()
    }
}

async fn terminal_requests_with_parent_tool_call(
    access: &gents_store::config_client::ConfigAccess,
    doc_ids: &[String],
) -> Result<Vec<String>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    use gents_protocol::request_lifecycle::RequestLifecycleState;

    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::LIFECYCLE_STATE)
            .field(fields::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID),
    )
    .filter(Filter::any_of(fields::DOC_ID, doc_ids))
    .render();
    let response = access.read(&rendered).await?;
    let Some(rows) = response
        .pointer("/data/AgentRequest")
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(Vec::new());
    };
    Ok(rows
        .iter()
        .filter(|row| {
            RequestLifecycleState::is_terminal_str(
                row.get("lifecycle_state")
                    .and_then(serde_json::Value::as_str),
            ) && row
                .get("caused_by_parent_tool_call_doc_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|parent| !parent.is_empty())
        })
        .filter_map(|row| row.get("_docID").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use gents_protocol::document_query::{
        fields::agent_request as request, Filter, Input, Query, Selection, Update,
    };
    use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
    use gents_store::identity::NodeIdentity;
    use nuclei::sync::{oneshot, CancellationToken};

    use super::{run_isolated_recovery_lanes, run_request_lease_repair_lane};

    async fn expire_lease(access: &gents_store::config_client::ConfigAccess, request_doc_id: &str) {
        let rendered = Update::doc(
            request_doc_id,
            Input::new().set(request::EXECUTION_LEASE_EXPIRES_AT, "2026-01-01T00:00:00Z"),
        )
        .returning(Selection::doc_id())
        .render();
        access
            .write_rendered("test.expire_request_lease", &rendered)
            .await
            .expect("expire request execution lease");
    }

    async fn read_lifecycle_state(
        access: &gents_store::config_client::ConfigAccess,
        request_doc_id: &str,
    ) -> Option<String> {
        let rendered = Query::select(Selection::new().field(request::LIFECYCLE_STATE))
            .filter(Filter::eq(request::DOC_ID, request_doc_id))
            .render();
        access
            .read(&rendered)
            .await
            .ok()?
            .pointer("/data/AgentRequest/0/lifecycle_state")?
            .as_str()
            .map(str::to_owned)
    }

    #[nuclei::test]
    async fn expired_requests_and_pending_interrupts_close_while_sibling_sweep_is_blocked() {
        let home = AgentHome::start("expired-lease-isolated-from-slow-sibling").await;
        let mut plain = ClaimedRequest::client_signed(&home, &home.binding)
            .ids("expired-plain-req", "expired-plain-session")
            .drive(Stage::Executing)
            .await;
        let mut interrupted = ClaimedRequest::client_signed(&home, &home.binding)
            .ids("expired-interrupted-req", "expired-interrupted-session")
            .drive(Stage::Executing)
            .await;
        let plain_doc_id = plain.doc_id.clone();
        let interrupted_doc_id = interrupted.doc_id.clone();

        let cancel = CancellationToken::new();
        let (initial_pass_tx, initial_pass_rx) = oneshot::channel::<()>();
        let (sibling_entered_tx, sibling_entered_rx) = oneshot::channel::<()>();
        let (sibling_release_tx, sibling_release_rx) = oneshot::channel::<()>();
        let sibling_finished = Arc::new(AtomicBool::new(false));
        let sibling_finished_flag = Arc::clone(&sibling_finished);
        let sibling_cancel = cancel.clone();

        let agents: Arc<dyn gents_store::agent_identity_watch::AgentIdentityWatch> =
            Arc::from(gents_toolcalls::test_support::FixedAgentIdentities::boxed(
                vec![home.agent_identity.clone()],
            ));
        let task = nuclei::spawn(run_isolated_recovery_lanes(
            run_request_lease_repair_lane(
                home.node.clone(),
                home.node_did().to_owned(),
                agents,
                Duration::from_millis(50),
                cancel.clone(),
                Some(initial_pass_tx),
            ),
            async move {
                let _ = sibling_entered_tx.send(());
                nuclei::select! {
                    biased;
                    _ = sibling_cancel.cancelled() => Ok(()),
                    _ = sibling_release_rx => {
                        sibling_finished_flag.store(true, Ordering::SeqCst);
                        Ok(())
                    }
                }
            },
        ));

        initial_pass_rx
            .await
            .expect("initial lease-repair pass completed while leases were live");
        sibling_entered_rx
            .await
            .expect("sibling sweep lane entered and is now blocked");
        assert_eq!(
            read_lifecycle_state(&home.user_access, &plain_doc_id)
                .await
                .as_deref(),
            Some("processing")
        );
        assert_eq!(
            read_lifecycle_state(&home.user_access, &interrupted_doc_id)
                .await
                .as_deref(),
            Some("processing")
        );

        // Record the pending interrupt while leases are live and renewed so the
        // periodic sweep cannot settle the request first. Then stop renewals and
        // keep the lifecycles alive until both requests settle so
        // `RequestLifecycle::drop` does not spawn a competing relinquishment.
        let interrupt_result =
            gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
                &home.user_access,
                &interrupted_doc_id,
                home.node_did(),
                Some(home.user.did()),
            )
            .await
            .expect("record pending interrupt on processing request");
        assert!(
            matches!(
                interrupt_result,
                gents_session::request::interrupt::RequestInterrupt::Interrupted {
                    already: false,
                    ..
                }
            ),
            "expected pending interrupt on live processing request, got {interrupt_result:?}"
        );

        plain.lifecycle.stop_renewal_for_test().await;
        interrupted.lifecycle.stop_renewal_for_test().await;
        expire_lease(&home.agent_access, &plain_doc_id).await;
        expire_lease(&home.agent_access, &interrupted_doc_id).await;

        let (plain_state, interrupted_state) = gents_store::test_support::found_on_node(
            &home.node,
            "expired requests close on periodic tick while sibling sweep remains blocked",
            || {
                let access = home.user_access.clone();
                let plain_doc_id = plain_doc_id.clone();
                let interrupted_doc_id = interrupted_doc_id.clone();
                async move {
                    let plain_state = read_lifecycle_state(&access, &plain_doc_id).await?;
                    let interrupted_state =
                        read_lifecycle_state(&access, &interrupted_doc_id).await?;
                    if gents_protocol::request_lifecycle::RequestLifecycleState::is_terminal_str(
                        Some(plain_state.as_str()),
                    ) && gents_protocol::request_lifecycle::RequestLifecycleState::is_terminal_str(
                        Some(interrupted_state.as_str()),
                    ) {
                        Some((plain_state, interrupted_state))
                    } else {
                        None
                    }
                }
            },
        )
        .await;

        assert_eq!(plain_state, "failed");
        assert_eq!(interrupted_state, "interrupted");
        assert!(
            !sibling_finished.load(Ordering::SeqCst),
            "expired requests must close without waiting for a stalled sibling sweep"
        );

        let _ = sibling_release_tx.send(());
        cancel.cancel();
        task.await
            .expect("isolated recovery lanes shut down cleanly");
        home.node.shutdown().await.expect("shut down test node");
    }
}
