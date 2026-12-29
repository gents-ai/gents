use super::*;
use crate::call::lifecycle::delivery::{RawPresentation, TerminalFields};

impl ToolCallLifecycle {
    pub async fn start_running(&mut self) -> Result<()> {
        self.start_running_with_time(None, None).await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn start_running_at(
        &mut self,
        now: chrono::DateTime<chrono::Utc>,
        expected_generation: &str,
    ) -> Result<()> {
        self.start_running_with_time(Some(now), Some(expected_generation))
            .await
    }

    async fn start_running_with_time(
        &mut self,
        fixture_now: Option<chrono::DateTime<chrono::Utc>>,
        expected_generation: Option<&str>,
    ) -> Result<()> {
        if let Some(expected) = expected_generation {
            anyhow::ensure!(
                self.execution_generation.as_deref() == Some(expected),
                "dispatch generation differs from accepted physical tool"
            );
        }
        if self.state == ToolCallState::Running {
            anyhow::bail!(
                "start_running cannot re-dispatch an already-running physical tool; recover its registered executor instead"
            );
        }
        if self.state.is_terminal() {
            return Err(
                crate::call::lifecycle::delivery::ToolDispatchRejection::LostRequestOwnership
                    .into(),
            );
        }
        self.ensure_state(&[ToolCallState::Pending], "start_running")?;
        if self.plugin_effect.is_some() {
            return self.start_running_plugin_effect().await;
        }
        if self.is_spawned_background() {
            return self.start_running_spawned_with_time(fixture_now).await;
        }
        self.start_running_canonical_with_time(fixture_now).await
    }

    pub async fn complete(&mut self, result: &str) -> Result<()> {
        let _ = self.complete_owned(result, None).await?;
        Ok(())
    }

    pub async fn complete_with_presentation(
        &mut self,
        result: &str,
        presentation: Option<gents_protocol::output::PayloadPresentation>,
    ) -> Result<()> {
        let _ = self.complete_owned(result, presentation).await?;
        Ok(())
    }

    pub async fn complete_raw_with_presentation(
        &mut self,
        raw: &str,
        rendered: &str,
        presentation: gents_protocol::output::PayloadPresentation,
    ) -> Result<bool> {
        self.complete_raw_with_presentation_with_time(raw, rendered, presentation, None)
            .await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn complete_raw_with_presentation_at(
        &mut self,
        raw: &str,
        rendered: &str,
        presentation: gents_protocol::output::PayloadPresentation,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool> {
        self.complete_raw_with_presentation_with_time(raw, rendered, presentation, Some(now))
            .await
    }

    async fn complete_raw_with_presentation_with_time(
        &mut self,
        raw: &str,
        rendered: &str,
        presentation: gents_protocol::output::PayloadPresentation,
        fixture_now: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Running], "complete")?;
        let fields = TerminalFields {
            state: ToolCallState::Completed,
            failure: None,
            cancel: None,
            completion_reason: None,
        };
        let updated = if let Some(now) = fixture_now {
            self.terminalize_raw_with_presentation_at(
                ToolCallState::Running,
                fields,
                RawPresentation {
                    raw,
                    rendered,
                    presentation,
                },
                "tool_call.complete_raw_with_presentation",
                now,
            )
            .await?
        } else {
            self.terminalize_raw_with_presentation(
                ToolCallState::Running,
                fields,
                raw,
                rendered,
                presentation,
                "tool_call.complete_raw_with_presentation",
            )
            .await?
        };
        // A published terminal already set `self.state`: a refused plugin
        // write publishes Failed instead.
        if !updated {
            self.sync_after_lost_running_compare("complete").await?;
        }
        Ok(updated)
    }

    pub async fn complete_owned(
        &mut self,
        result: &str,
        presentation: Option<gents_protocol::output::PayloadPresentation>,
    ) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Running], "complete")?;

        if !self
            .terminalize_with_presentation(
                ToolCallState::Running,
                super::super::delivery::TerminalFields {
                    state: ToolCallState::Completed,
                    failure: None,
                    cancel: None,
                    completion_reason: None,
                },
                result,
                presentation,
                false,
                "tool_call.complete_delivery",
            )
            .await?
        {
            self.sync_after_lost_running_compare("complete").await?;
            return Ok(false);
        }
        Ok(true)
    }

    pub async fn fail(&mut self, result: &str, failure: super::FailureClass) -> Result<()> {
        let _ = self.fail_owned(result, failure, None).await?;
        Ok(())
    }

    pub async fn fail_with_presentation(
        &mut self,
        result: &str,
        failure: super::FailureClass,
        presentation: Option<gents_protocol::output::PayloadPresentation>,
    ) -> Result<()> {
        let _ = self.fail_owned(result, failure, presentation).await?;
        Ok(())
    }

    pub(crate) async fn fail_raw_with_presentation(
        &mut self,
        raw: &str,
        rendered: &str,
        failure: super::FailureClass,
        presentation: gents_protocol::output::PayloadPresentation,
    ) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Running], "fail")?;
        let updated = self
            .terminalize_raw_with_presentation(
                ToolCallState::Running,
                TerminalFields {
                    state: ToolCallState::Failed,
                    failure: Some(failure),
                    cancel: None,
                    completion_reason: None,
                },
                raw,
                rendered,
                presentation,
                "tool_call.fail_raw_with_presentation",
            )
            .await?;
        if updated {
            self.state = ToolCallState::Failed;
            self.failure_class = Some(failure);
        } else {
            self.sync_after_lost_running_compare("fail").await?;
        }
        Ok(updated)
    }

    pub(crate) async fn fail_with_command_denial(
        &mut self,
        result: &str,
        denial: &CommandPolicyDenial,
    ) -> Result<bool> {
        let _ = denial;
        self.fail_owned(result, FailureClass::PolicyDenied, None)
            .await
    }

    pub async fn fail_owned(
        &mut self,
        result: &str,
        failure: super::FailureClass,
        presentation: Option<gents_protocol::output::PayloadPresentation>,
    ) -> Result<bool> {
        self.fail_owned_inner(result, failure, presentation, None, false)
            .await
    }

    /// A failure by a writer that does not own the execution, which adopts a
    /// terminal the owner committed first.
    pub(crate) async fn fail_owned_with_completion_reason(
        &mut self,
        result: &str,
        failure: super::FailureClass,
        completion_reason: &str,
    ) -> Result<bool> {
        self.fail_owned_inner(result, failure, None, Some(completion_reason), true)
            .await
    }

    async fn fail_owned_inner(
        &mut self,
        result: &str,
        failure: super::FailureClass,
        presentation: Option<gents_protocol::output::PayloadPresentation>,
        completion_reason: Option<&str>,
        adopt_competing_terminal: bool,
    ) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Running], "fail")?;

        if !self
            .terminalize_with_presentation(
                ToolCallState::Running,
                super::super::delivery::TerminalFields {
                    state: ToolCallState::Failed,
                    failure: Some(failure),
                    cancel: None,
                    completion_reason,
                },
                result,
                presentation,
                adopt_competing_terminal,
                "tool_call.fail_delivery",
            )
            .await?
        {
            self.sync_after_lost_running_compare("fail").await?;
            return Ok(false);
        }
        Ok(true)
    }

    pub async fn spawn_failed(&mut self, failure: super::FailureClass, reason: &str) -> Result<()> {
        self.spawn_failed_with_details(failure, reason, None).await
    }

    pub(crate) async fn spawn_failed_with_command_denial(
        &mut self,
        reason: &str,
        denial: &CommandPolicyDenial,
    ) -> Result<()> {
        let _ = denial;
        self.spawn_failed_with_details(FailureClass::PolicyDenied, reason, None)
            .await
    }

    async fn spawn_failed_with_details(
        &mut self,
        failure: super::FailureClass,
        reason: &str,
        command_denial: Option<&CommandPolicyDenial>,
    ) -> Result<()> {
        self.ensure_state(&[ToolCallState::Pending], "spawn_failed")?;

        let _ = command_denial;
        let failed = self
            .terminalize_with_delivery(
                ToolCallState::Pending,
                super::super::delivery::TerminalFields {
                    state: ToolCallState::Failed,
                    failure: Some(failure),
                    cancel: None,
                    completion_reason: None,
                },
                reason,
                "tool_call.spawn_failed_delivery",
            )
            .await?;
        anyhow::ensure!(
            failed,
            "spawn_failed lost its pending compare for tool_call_id={}",
            self.tool_call_id
        );
        Ok(())
    }

    pub async fn timeout(&mut self) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Running], "timeout")?;
        let message = format!(
            "tool call deadline exceeded at {}",
            self.deadline_at.to_rfc3339()
        );
        let fields = super::super::delivery::TerminalFields {
            state: ToolCallState::TimedOut,
            failure: Some(FailureClass::External),
            cancel: Some(CancelCause::Deadline),
            completion_reason: None,
        };
        let updated = self
            .terminalize_raw_with_presentation(
                ToolCallState::Running,
                fields,
                &message,
                &message,
                gents_protocol::output::PayloadPresentation::Full,
                "tool_call.timeout_delivery",
            )
            .await?;
        if !updated {
            self.sync_after_lost_running_compare("timeout").await?;
            return Ok(false);
        }
        Ok(true)
    }

    pub async fn timeout_with_presentation(
        &mut self,
        result: &str,
        presentation: Option<gents_protocol::output::PayloadPresentation>,
    ) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Running], "timeout")?;
        let fields = super::super::delivery::TerminalFields {
            state: ToolCallState::TimedOut,
            failure: Some(FailureClass::External),
            cancel: Some(CancelCause::Deadline),
            completion_reason: None,
        };
        if !self
            .terminalize_with_presentation(
                ToolCallState::Running,
                fields,
                result,
                presentation,
                false,
                "tool_call.timeout_delivery",
            )
            .await?
        {
            self.sync_after_lost_running_compare("timeout").await?;
            return Ok(false);
        }
        Ok(true)
    }

    pub async fn timeout_raw_with_presentation(
        &mut self,
        raw: &str,
        bounded: &str,
        presentation: gents_protocol::output::PayloadPresentation,
    ) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Running], "timeout")?;
        let fields = super::super::delivery::TerminalFields {
            state: ToolCallState::TimedOut,
            failure: Some(FailureClass::External),
            cancel: Some(CancelCause::Deadline),
            completion_reason: None,
        };
        if !self
            .terminalize_raw_with_presentation(
                ToolCallState::Running,
                fields,
                raw,
                bounded,
                presentation,
                "tool_call.timeout_delivery",
            )
            .await?
        {
            self.sync_after_lost_running_compare("timeout").await?;
            return Ok(false);
        }
        Ok(true)
    }

    pub async fn cancel_before_dispatch(&mut self, cause: CancelCause) -> Result<()> {
        self.cancel_before_dispatch_owned(cause).await?;
        Ok(())
    }

    /// Returns whether this cancellation won the pending row before dispatch.
    pub(crate) async fn cancel_before_dispatch_owned(
        &mut self,
        cause: CancelCause,
    ) -> Result<bool> {
        self.ensure_state(&[ToolCallState::Pending], "cancel_before_dispatch")?;
        self.terminalize_with_delivery(
            ToolCallState::Pending,
            super::super::delivery::TerminalFields {
                state: ToolCallState::Cancelled,
                failure: None,
                cancel: Some(cause),
                completion_reason: None,
            },
            "tool call cancelled before dispatch",
            "tool_call.cancel_before_dispatch_delivery",
        )
        .await
    }
}
