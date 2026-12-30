use super::*;
use anyhow::Context;
use gents_protocol::tool_call::ToolCallState;

mod observation;

/// Document invalidations are live-only; quiet and closed feeds still require
/// bounded durable observation without resubmitting or cancelling the process.
const BACKGROUND_TOOL_RESCAN_INTERVAL: Duration = Duration::from_secs(5);

fn background_change_relevant(
    batch: &events::DocumentChangeBatch,
    tool_collection: &str,
    tool_doc_id: &str,
    request_collection: &str,
    caller_doc_id: Option<&str>,
) -> bool {
    batch.resync_required
        || batch.changes.iter().any(|change| {
            if change.doc_id.is_empty() {
                true
            } else if change.collection_id == tool_collection {
                change.doc_id == tool_doc_id
            } else if change.collection_id == request_collection {
                caller_doc_id.is_none_or(|doc_id| change.doc_id == doc_id)
            } else {
                true
            }
        })
}

impl DefraSessionHook {
    pub(super) async fn take_owned_in_flight_lifecycle(
        &self,
        internal_call_id: &str,
    ) -> Option<ToolCallLifecycle> {
        self.in_flight_lifecycles
            .lock()
            .await
            .remove(internal_call_id)
    }

    pub(super) async fn load_authorized_background_tool(
        &self,
        caller: &ProcessControlScope,
        tool_call_id: &str,
    ) -> anyhow::Result<ToolCallLifecycle> {
        let Some(mut lifecycle) = ToolCallLifecycle::load_as(
            self.node.clone(),
            self.actor
                .clone()
                .context("hook has no selected agent identity")?,
            &caller.session_id,
            tool_call_id,
        )
        .await?
        else {
            anyhow::bail!("background tool call {tool_call_id} was not found");
        };
        if !caller.authorizes(
            lifecycle.session_id(),
            lifecycle.node_did(),
            lifecycle.requester_did(),
        ) || lifecycle.await_mode() != AwaitMode::Background
        {
            anyhow::bail!("background tool call {tool_call_id} is not manageable by this session");
        }
        lifecycle.bind_agent_signer(self.agent_signer.clone())?;
        Ok(lifecycle)
    }

    pub(super) async fn await_background_tool(
        &self,
        caller: &ProcessControlScope,
        tool_call_id: &str,
        caller_deadline_at: chrono::DateTime<chrono::Utc>,
        wait_deadline_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<String> {
        let changes = gents_store::subscription_source::subscribe_collections(
            &self.node,
            ["AgentToolCall", "AgentRequest"],
        )?;
        let changes = futures::stream::unfold(changes, |mut changes| async move {
            changes.recv().await.map(|batch| (batch, changes))
        });
        futures::pin_mut!(changes);
        self.await_background_tool_observing(
            caller,
            tool_call_id,
            caller_deadline_at,
            wait_deadline_at,
            changes,
        )
        .await
    }

    pub async fn await_background_tool_observing<S>(
        &self,
        caller: &ProcessControlScope,
        tool_call_id: &str,
        caller_deadline_at: chrono::DateTime<chrono::Utc>,
        wait_deadline_at: chrono::DateTime<chrono::Utc>,
        mut changes: S,
    ) -> anyhow::Result<String>
    where
        S: futures::Stream<Item = events::DocumentChangeBatch> + Unpin,
    {
        let collections = gents_store::subscription_source::collection_ids(
            &self.node,
            ["AgentToolCall", "AgentRequest"],
        )?;
        let mut observation = observation::Observation::new(
            nuclei::time::Instant::now() + BACKGROUND_TOOL_RESCAN_INTERVAL,
            true,
        );
        loop {
            let lifecycle = self
                .load_authorized_background_tool(caller, tool_call_id)
                .await?;
            match lifecycle.kind() {
                crate::call::lifecycle::ToolRowKind::SessionMessage => {
                    anyhow::bail!(
                        "{tool_call_id} is an {} session-message call; process wait only accepts process spawn handles. Inspect the child session with sessions or agent (argv: [\"read\", ...]) using the session_id returned instead",
                        lifecycle.tool_name()
                    );
                }
                crate::call::lifecycle::ToolRowKind::PluginJob => {
                    anyhow::bail!(
                        "{tool_call_id} is a {} call; process wait only accepts process spawn handles, and its result arrives only as a completion message",
                        lifecycle.tool_name()
                    );
                }
                _ => {}
            }
            if lifecycle.is_terminal() {
                return self.background_tool_envelope(lifecycle, "terminal").await;
            }

            // Waiting is observational; ending this caller's turn must not
            // revoke the separately budgeted background job.
            let interruption =
                gents_session::request::interrupt::observe_request_interrupted_at_with_access(
                    &self.actor_access()?,
                    &caller.request_id,
                    &caller.node_did,
                    &caller.session_id,
                    caller.requester_did.as_deref(),
                )
                .await?;
            if interruption.interrupted_at.is_some() {
                return self
                    .background_tool_envelope(lifecycle, "caller_interrupted")
                    .await;
            }

            let now = chrono::Utc::now();
            if now >= caller_deadline_at {
                return self
                    .background_tool_envelope(lifecycle, "caller_deadline_exceeded")
                    .await;
            }

            // A bounded wait reports the process as still running; it never
            // cancels it.
            if now >= wait_deadline_at {
                return self
                    .background_tool_envelope(lifecycle, "wait_timeout")
                    .await;
            }

            let remaining = (caller_deadline_at.min(wait_deadline_at) - now)
                .to_std()
                .unwrap_or(Duration::from_millis(0));
            let tool_doc_id = lifecycle
                .doc_id()
                .context("background observation requires physical tool identity")?;
            observation
                .wait(
                    &mut changes,
                    nuclei::time::Instant::now() + remaining,
                    BACKGROUND_TOOL_RESCAN_INTERVAL,
                    |batch| {
                        background_change_relevant(
                            batch,
                            &collections[0],
                            tool_doc_id,
                            &collections[1],
                            interruption.request_doc_id.as_deref(),
                        )
                    },
                )
                .await;
        }
    }

    pub(super) async fn background_tool_envelope(
        &self,
        lifecycle: ToolCallLifecycle,
        reason: &str,
    ) -> anyhow::Result<String> {
        let tool_doc_id = lifecycle
            .doc_id()
            .context("background result requires physical tool identity")?;
        let result = if lifecycle.is_spawned_background()
            || gents_session::command_policy::is_bash_tool_name(lifecycle.tool_name())
        {
            gents_session::session::tool_output_rows::observe_canonical_tool_output_with_access(
                &self.actor_access()?,
                tool_doc_id,
                lifecycle
                    .request_doc_id()
                    .context("spawned background result requires request identity")?,
                lifecycle.session_id(),
                lifecycle.node_did(),
                lifecycle.requester_did(),
            )
            .await?
            .into_text()
        } else {
            let message = load_tool_call_result(
                &self.actor_access()?,
                tool_doc_id,
                lifecycle.node_did(),
                lifecycle.session_id(),
                lifecycle.requester_did(),
            )
            .await?;
            gents_session::tool_call::query::result::render_tool_result(&message)?
        };
        let now = chrono::Utc::now();
        let started_at = lifecycle
            .started_at()
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true));
        let completed_at = lifecycle
            .completed_at()
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true));
        let projection = gents_protocol::wait_status::WaitStatusProjection::from_parts(
            Some(lifecycle.state().as_str()),
            started_at.as_deref(),
            completed_at.as_deref(),
            now,
        );
        let evidence = crate::background::status::OutputEvidence::from_text(&result);
        let status = lifecycle.state().as_str();
        let is_terminal = lifecycle.is_terminal();
        let error = if lifecycle.state() == ToolCallState::Completed {
            serde_json::Value::Null
        } else {
            json!({
                "reason": reason,
                "failure_class": "external"
            })
        };
        let elapsed_seconds = projection
            .running_elapsed_seconds
            .or(projection.terminal_elapsed_seconds);
        let started_at_rendered = projection
            .started_at
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true));
        let completed_at_rendered = projection
            .completed_at
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true));
        let read_at = now.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        if is_terminal {
            Ok(json_envelope_with_bounded_result(
                json!({
                    "ok": lifecycle.state() == ToolCallState::Completed,
                    "tool_call_id": lifecycle.tool_call_id(),
                    "tool_name": lifecycle.tool_name(),
                    "await_mode": "background",
                    "status": status,
                    "started_at": started_at_rendered,
                    "completed_at": completed_at_rendered,
                    "elapsed_seconds": elapsed_seconds,
                    "terminal_elapsed_seconds": projection.terminal_elapsed_seconds,
                    "available_bytes": evidence.total_bytes,
                    "read_at": read_at,
                    "result": serde_json::Value::Null,
                    "error": error
                }),
                "result",
                &result,
                lifecycle.tool_name(),
                &self.truncation_limits,
            ))
        } else {
            let mut payload = json!({
                "ok": false,
                "tool_call_id": lifecycle.tool_call_id(),
                "tool_name": lifecycle.tool_name(),
                "await_mode": "background",
                "status": status,
                "started_at": started_at_rendered,
                "completed_at": completed_at_rendered,
                "elapsed_seconds": elapsed_seconds,
                "terminal_elapsed_seconds": projection.terminal_elapsed_seconds,
                "available_bytes": evidence.total_bytes,
                "preview": evidence.preview,
                "preview_truncated": evidence.preview_truncated,
                "read_at": read_at,
                "result": serde_json::Value::Null,
                "error": error
            });
            if reason == "wait_timeout" {
                payload["hint"] = json!(
                    "Process is still running. Do not chain repeated process wait calls (which risks request lease expiry); end your turn to receive the automatic background-completion wake, or inspect partial output with process read."
                );
            }
            Ok(payload.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::background_change_relevant;

    #[test]
    fn background_wait_classifies_changes_and_wakes_as_the_lean_model_says() {
        use super::observation::{classify, Observation};
        use gents_lean_vocab::families::background_wait_change_classification::Observed;

        gents_lean_vocab::families::background_wait_change_classification::replay::<
            super::observation::Change,
            super::observation::Wake,
        >(|poll| {
            let batch = events::DocumentChangeBatch {
                changes: poll
                    .changes
                    .iter()
                    .map(|change| events::DocumentChange {
                        collection_id: change.collection.clone(),
                        doc_id: change.doc_id.clone(),
                        has_local_write: false,
                    })
                    .collect(),
                resync_required: poll.resync_required,
                updates: 1,
            };
            let change = classify((!poll.feed_closed).then_some(&batch), |batch| {
                background_change_relevant(
                    batch,
                    &poll.tool_collection,
                    &poll.tool_doc_id,
                    &poll.request_collection,
                    poll.caller_doc_id.as_deref(),
                )
            });
            let now = nuclei::time::Instant::now();
            let later = now + std::time::Duration::from_secs(60);
            let mut observation = Observation::new(later, poll.feed_open);
            let wake = observation.wake(now, later, false, change);
            observation.observe_change(change);
            Observed {
                change,
                wake,
                feed_open: observation.feed_open(),
            }
        });
    }

    #[test]
    fn background_invalidations_preserve_exact_scope_and_resync() {
        for (collection_id, doc_id, caller, resync, relevant) in [
            ("tools", "tool", Some("caller"), false, true),
            ("tools", "other-tool", Some("caller"), false, false),
            ("tools", "", Some("caller"), false, true),
            ("requests", "", Some("caller"), false, true),
            ("requests", "caller", Some("caller"), false, true),
            ("requests", "other-caller", Some("caller"), false, false),
            ("requests", "other-caller", None, false, true),
            ("unknown", "unrelated", Some("caller"), false, true),
            ("tools", "other-tool", Some("caller"), true, true),
        ] {
            let batch = events::DocumentChangeBatch {
                changes: vec![events::DocumentChange {
                    collection_id: collection_id.into(),
                    doc_id: doc_id.into(),
                    has_local_write: false,
                }],
                resync_required: resync,
                updates: 1,
            };
            assert_eq!(
                background_change_relevant(&batch, "tools", "tool", "requests", caller),
                relevant,
                "collection={collection_id} document={doc_id} caller={caller:?} resync={resync}"
            );
        }
        let mut batch = events::DocumentChangeBatch::default();
        assert!(!background_change_relevant(
            &batch,
            "tools",
            "tool",
            "requests",
            Some("caller")
        ));
        batch.resync_required = true;
        assert!(background_change_relevant(
            &batch,
            "tools",
            "tool",
            "requests",
            Some("caller")
        ));
    }
}
