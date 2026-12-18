use super::*;
use crate::call::hook::ToolResultHookAction;
use crate::call::lifecycle::ToolCallLifecycle;
use gents_loop::tool_call_lifecycle::ToolOutcome;
use gents_protocol::tool_call::ToolCallState;
use gents_session::request::streaming::AcceptedToolCall;
use std::sync::atomic::Ordering;

/// Whether the call's effect had committed when its write failed (Lean `PersistenceStage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolPersistenceStage {
    BeforeEffect,
    AfterEffect,
}

/// Lean `ToolDispatch.persistenceFailureAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPersistenceAction {
    DenyRetryable,
    ReportNotRepeatable,
    Terminate,
}

/// Marks an error raised after the call's effect committed.
#[derive(Debug, thiserror::Error)]
#[error("after the call's effect committed")]
pub struct AfterEffect;

/// Tags a failure of a write that follows the call's committed effect.
pub fn after_effect<T>(result: anyhow::Result<T>) -> anyhow::Result<T> {
    result.map_err(|error| error.context(AfterEffect))
}

pub fn persistence_stage(error: &anyhow::Error) -> ToolPersistenceStage {
    if error.downcast_ref::<AfterEffect>().is_some() {
        ToolPersistenceStage::AfterEffect
    } else {
        ToolPersistenceStage::BeforeEffect
    }
}

pub fn tool_persistence_action(
    stage: ToolPersistenceStage,
    error: &anyhow::Error,
) -> ToolPersistenceAction {
    use gents_store::config_client::{
        classified_conflict_repeatable, transient_store_class_in, StoreTransientClass,
    };
    let uncommitted = match classified_conflict_repeatable(error) {
        Some(repeatable) => repeatable,
        None => match transient_store_class_in(error.as_ref()) {
            StoreTransientClass::TransientUncommitted => true,
            StoreTransientClass::TransientUnknownOutcome => false,
            StoreTransientClass::NotTransient => return ToolPersistenceAction::Terminate,
        },
    };
    match (stage, uncommitted) {
        (ToolPersistenceStage::BeforeEffect, true) => ToolPersistenceAction::DenyRetryable,
        _ => ToolPersistenceAction::ReportNotRepeatable,
    }
}

pub(in crate::call::hook) fn store_busy_payload(tool_name: &str, repeatable: bool) -> String {
    let message = if repeatable {
        "the store was busy and this call was not run; call it again with the same arguments"
    } else {
        "the store was busy and this call may have run; its result was not kept; check its effect before calling it again"
    };
    json_string(json!({
        "ok": false,
        "failure_class": "service_unavailable",
        "code": "store_busy",
        "path": "/",
        "message": message,
        "retryable": repeatable,
        "tool_name": tool_name,
    }))
}

/// The call a refusal is about, for its log line and its row.
pub struct RefusedCall<'a> {
    pub tool_name: &'a str,
    pub internal_call_id: &'a str,
    pub accepted: Option<&'a AcceptedToolCall>,
}

impl DefraSessionHook {
    /// Refuses one call: settles its row from what the store holds, then answers it. A
    /// row that cannot be settled would block the request's completion, so it ends the turn.
    pub(in crate::call::hook) async fn refuse_call(
        &self,
        action: ToolPersistenceAction,
        call: &RefusedCall<'_>,
        error: &anyhow::Error,
    ) -> ToolCallHookAction {
        let repeatable = action == ToolPersistenceAction::DenyRetryable;
        let payload = store_busy_payload(call.tool_name, repeatable);
        if let Some(reason) = self.refusal_limit_reached(call, error) {
            return ToolCallHookAction::Terminate { reason };
        }
        if let Err(settle_error) = self.settle_refusal(call, &payload).await {
            tracing::error!(%settle_error, tool_call_id = call.internal_call_id, "a refused tool call's row could not be settled");
            return ToolCallHookAction::Terminate {
                reason: format!("a refused tool call could not be settled: {settle_error}"),
            };
        }
        self.skip_tool_result(call.tool_name, payload)
    }

    async fn settle_refusal(&self, call: &RefusedCall<'_>, payload: &str) -> anyhow::Result<()> {
        if let Some(accepted) = call.accepted {
            return self
                .settle_row(
                    &accepted.tool_call_doc_id,
                    &accepted.actor,
                    &accepted.session_id,
                    |row| row.bind_agent_signer(accepted.agent_signer.clone()),
                    payload,
                )
                .await;
        }
        let effect = self
            .effect_lifecycles
            .lock()
            .await
            .get(call.internal_call_id)
            .cloned();
        let Some(effect) = effect else {
            return Ok(());
        };
        let doc_id = effect
            .doc_id()
            .ok_or_else(|| anyhow::anyhow!("refused plugin child has no physical identity"))?;
        self.settle_row(
            doc_id,
            effect.actor(),
            effect.session_id(),
            |row| row.inherit_signer(&effect),
            payload,
        )
        .await
    }

    /// Counts a refusal toward the consecutive limit (Lean `refusalsExhausted`); the reason
    /// to end the turn once the limit is reached.
    pub(in crate::call::hook) fn refusal_limit_reached(
        &self,
        call: &RefusedCall<'_>,
        error: &anyhow::Error,
    ) -> Option<String> {
        self.counters.refusals.fetch_add(1, Ordering::Relaxed);
        let streak = self.counters.refusal_streak.fetch_add(1, Ordering::Relaxed) + 1;
        let (request_doc_id, session_id, doc_id) = call.accepted.map_or(("", "", ""), |a| {
            (
                a.request_doc_id.as_str(),
                a.session_id.as_str(),
                a.tool_call_doc_id.as_str(),
            )
        });
        tracing::warn!(
            %error, tool_name = call.tool_name, tool_call_id = call.internal_call_id,
            tool_call_doc_id = doc_id, request_doc_id, session_id, streak,
            conflict = gents_store::config_client::classified_conflict_detail(error),
            "a tool call conflicted in the store and was refused"
        );
        refusals_exhausted(streak)
            .then(|| format!("the store stayed busy through {streak} consecutive tool calls"))
    }

    /// Fails a row the store still holds unsettled; a settled row stays as it is.
    pub(in crate::call::hook) async fn settle_row(
        &self,
        tool_call_doc_id: &str,
        actor: &identity::Did,
        session_id: &str,
        bind_signer: impl FnOnce(&mut ToolCallLifecycle) -> anyhow::Result<()>,
        payload: &str,
    ) -> anyhow::Result<()> {
        let mut row = ToolCallLifecycle::load_by_doc_id_as(
            self.node.clone(),
            actor.clone(),
            tool_call_doc_id,
            &self.node_did,
            session_id,
            self.active_requester_did().await.as_deref(),
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("refused tool call has no stored row"))?;
        bind_signer(&mut row)?;
        match row.state() {
            ToolCallState::Pending => {
                row.spawn_failed(FailureClass::ServiceUnavailable, payload)
                    .await
            }
            ToolCallState::Running => row
                .fail_raw_with_presentation(
                    payload,
                    payload,
                    FailureClass::ServiceUnavailable,
                    gents_protocol::output::PayloadPresentation::Full,
                )
                .await
                .map(|_| ()),
            _ => Ok(()),
        }
    }
}

impl DefraSessionHook {
    /// A result that conflicted in the store: the call ran, so it is settled as failed and
    /// the model is told to check before repeating. An unsettled row ends the turn.
    pub(in crate::call::hook) async fn refuse_unstored_result(
        &self,
        row: &ToolCallLifecycle,
        tool_name: &str,
        internal_call_id: &str,
        error: &anyhow::Error,
    ) -> ToolResultHookAction {
        let call = RefusedCall {
            tool_name,
            internal_call_id,
            accepted: None,
        };
        if let Some(reason) = self.refusal_limit_reached(&call, error) {
            return ToolResultHookAction::Terminate { reason };
        }
        let payload = store_busy_payload(tool_name, false);
        tracing::error!(
            %error, tool_name, tool_call_id = internal_call_id,
            tool_call_doc_id = row.doc_id(), request_doc_id = row.request_doc_id(),
            session_id = row.session_id(),
            "a tool call ran but its result was not stored"
        );
        if let Some(doc_id) = row.doc_id() {
            let settled = self
                .settle_row(
                    doc_id,
                    row.actor(),
                    row.session_id(),
                    |reloaded| reloaded.inherit_signer(row),
                    &payload,
                )
                .await;
            if let Err(settle_error) = settled {
                tracing::error!(%settle_error, tool_call_doc_id = doc_id, "a tool result's row could not be settled");
                return ToolResultHookAction::Terminate {
                    reason: format!("a tool result could not be settled: {settle_error}"),
                };
            }
        }
        ToolResultHookAction::replace_outcome(ToolOutcome::Failed {
            class: FailureClass::ServiceUnavailable,
            denial: None,
            text: payload,
        })
    }
}

/// Lean `ToolDispatch.refusalsExhausted`.
pub fn refusals_exhausted(streak: u32) -> bool {
    streak >= REFUSAL_LIMIT
}

const REFUSAL_LIMIT: u32 = 3;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::hook::{DefraSessionHook, FailurePolicy};
    use crate::call::lifecycle::admission_fixture::{
        published_admission, PublishedAdmission, PublishedAdmissionOptions,
    };

    async fn settled(start_running: bool, complete_first: bool) -> (ToolCallState, ToolCallState) {
        let PublishedAdmission {
            node,
            node_did,
            mut tool,
            ..
        } = published_admission(PublishedAdmissionOptions {
            name: format!("settle-{start_running}-{complete_first}"),
            start_running,
            ..Default::default()
        })
        .await
        .unwrap();
        if complete_first {
            tool.complete("done").await.unwrap();
        }
        let hook = DefraSessionHook::with_identity(node, &node_did, FailurePolicy::default());
        hook.set_active_request_binding(None, None, tool.requester_did().map(str::to_owned))
            .await;
        let doc = tool.doc_id().unwrap().to_owned();
        hook.settle_row(
            &doc,
            tool.actor(),
            tool.session_id(),
            |row| row.inherit_signer(&tool),
            &store_busy_payload("tool", true),
        )
        .await
        .unwrap();
        let after = ToolCallLifecycle::load_by_doc_id_as(
            tool.node().clone(),
            tool.actor().clone(),
            &doc,
            tool.node_did(),
            tool.session_id(),
            tool.requester_did(),
        )
        .await
        .unwrap()
        .unwrap();
        (tool.state(), after.state())
    }

    #[nuclei::test]
    async fn a_running_row_is_failed() {
        assert_eq!(settled(true, false).await.1, ToolCallState::Failed);
    }

    #[nuclei::test]
    async fn a_pending_row_is_failed() {
        assert_eq!(settled(false, false).await.1, ToolCallState::Failed);
    }

    #[nuclei::test]
    async fn a_settled_row_stays_as_it_is() {
        assert_eq!(settled(true, true).await.1, ToolCallState::Completed);
    }

    #[nuclei::test]
    async fn an_abandoned_dispatch_settles_a_pending_plugin_child_before_it_is_skipped() {
        use gents_loop::SessionHook;

        let (
            PublishedAdmission {
                node,
                node_did,
                tool,
                ..
            },
            _request_owner,
        ) = crate::call::lifecycle::admission_fixture::published_admission_with_owner(
            PublishedAdmissionOptions {
                name: "refused-plugin-child".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let hook = DefraSessionHook::with_identity(node, &node_did, FailurePolicy::default());
        hook.set_active_request_binding(None, None, tool.requester_did().map(str::to_owned))
            .await;
        hook.in_flight_lifecycles
            .lock()
            .await
            .insert("parent".into(), tool);
        let child = hook
            .admit_tool_effect(
                "parent",
                1,
                "tool",
                "{}",
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        let error = anyhow::Error::from(
            gents_store::config_client::transient_store_failure_for_test(
                gents_store::config_client::StoreTransientClass::TransientUnknownOutcome,
            ),
        );
        let call = RefusedCall {
            tool_name: "tool",
            internal_call_id: &child,
            accepted: None,
        };
        let action = tool_persistence_action(ToolPersistenceStage::BeforeEffect, &error);
        assert_eq!(action, ToolPersistenceAction::ReportNotRepeatable);
        assert!(matches!(
            hook.refuse_call(action, &call, &error).await,
            ToolCallHookAction::Skip { .. }
        ));
        hook.finish_tool_effect(&child, None).await.unwrap();
    }

    #[nuclei::test]
    async fn a_refusal_without_an_accepted_binding_still_answers_and_the_limit_ends_the_turn() {
        let PublishedAdmission { node, node_did, .. } =
            published_admission(PublishedAdmissionOptions {
                name: "refusal-limit".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let hook = DefraSessionHook::with_identity(node, &node_did, FailurePolicy::default());
        let error = anyhow::Error::from(gents_store::config_client::classified_conflict_for_test());
        let call = RefusedCall {
            tool_name: "tool",
            internal_call_id: "call",
            accepted: None,
        };
        let mut answers = Vec::new();
        for _ in 0..4 {
            answers.push(
                hook.refuse_call(ToolPersistenceAction::DenyRetryable, &call, &error)
                    .await,
            );
        }
        assert!(answers[..2]
            .iter()
            .all(|answer| matches!(answer, ToolCallHookAction::Skip { .. })));
        assert!(matches!(answers[2], ToolCallHookAction::Terminate { .. }));
        assert_eq!(hook.stats().conflict_refusals, 4);
        assert_eq!(hook.stats().persistence_failures, 0);
    }

    #[test]
    fn the_refusal_limit_is_the_lean_streak_limit() {
        gents_lean_vocab::families::tool_dispatch_persistence_refusal_streak::replay(|input| {
            refusals_exhausted(u32::try_from(input.streak).unwrap())
        });
    }

    #[nuclei::test]
    async fn a_released_spawn_child_leaves_the_conflict_before_the_effect() {
        let (PublishedAdmission { mut tool, .. }, _request_owner) =
            crate::call::lifecycle::admission_fixture::published_admission_with_owner(
                PublishedAdmissionOptions {
                    name: "release-child".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let child = tool
            .admit_spawned_background(
                crate::call::lifecycle::SpawnedBackgroundToolAdmission {
                    tool_name: "background_worker".into(),
                    deadline_at: tool.deadline_at,
                    selected_tool_identity: None,
                },
                "{\"ok\":true}",
            )
            .await
            .unwrap();
        let child_doc = child.doc_id().unwrap().to_owned();
        let conflict =
            anyhow::Error::from(gents_store::config_client::classified_conflict_for_test());
        let error = tool.release_child(&child_doc, conflict).await;
        assert_eq!(
            persistence_stage(&error),
            ToolPersistenceStage::BeforeEffect
        );
        assert_eq!(
            tool_persistence_action(persistence_stage(&error), &error),
            ToolPersistenceAction::DenyRetryable
        );
        let released = ToolCallLifecycle::load_by_doc_id_as(
            tool.node().clone(),
            tool.actor().clone(),
            &child_doc,
            tool.node_did(),
            tool.session_id(),
            tool.requester_did(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(released.state(), ToolCallState::Failed);
    }
}
