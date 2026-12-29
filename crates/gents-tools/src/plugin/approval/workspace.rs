use std::path::Path;

use anyhow::{Context as _, Result};
use gents_loop::tool_policy::workspace_permissions::Route;

mod command;
mod file;

pub(crate) use command::guard_home as command_guard_home;
pub use command::{authorize_command, writable_root as command_writable_root};
pub(crate) use file::authorize_file_mutation;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use gents_session::plugin_approval::workspace::command_context_home;
pub(crate) use gents_session::plugin_approval::workspace::{
    binding_route, context, validate_binding, Binding, BindingAction, BindingDecision,
    BindingError, Context, Mode,
};
#[cfg(test)]
pub(crate) use gents_session::plugin_approval::workspace::{
    command_grant, default_review_task, for_request, has_command_grant, preferences_file, resolve,
    revoke_commands, save_mode, ReviewInvocation, ReviewTaskSelection, Reviewer, SelectionChanged,
    Settings, WorkspaceKey,
};

#[derive(Clone, Debug)]
pub struct ActionConsent(pub gents_session::plugin_approval::workspace::ActionConsent);

impl ActionConsent {
    pub(crate) fn validate(&self) -> Result<()> {
        self.0.validate()
    }

    pub(crate) fn validate_plugin(
        &self,
        plugin: &str,
        artifact_digest: &str,
        input_digest: &str,
    ) -> Result<()> {
        self.0
            .validate_plugin(plugin, artifact_digest, input_digest)
    }
}

impl gents_pack::plugin::InvocationConsent for ActionConsent {
    fn validate(&self) -> Result<()> {
        ActionConsent::validate(self)
    }

    fn validate_plugin(
        &self,
        plugin: &str,
        artifact_digest: &str,
        input_digest: &str,
    ) -> Result<()> {
        ActionConsent::validate_plugin(self, plugin, artifact_digest, input_digest)
    }
}

pub fn action_consent(context: &Context, home: &Path, binding: Binding) -> ActionConsent {
    ActionConsent(gents_session::plugin_approval::workspace::action_consent(
        context, home, binding,
    ))
}

async fn authorize_binding(
    call: &gents_loop::tool::ToolCallEnvelope,
    home: &Path,
    decision: BindingDecision,
    denied: &str,
) -> Result<Binding> {
    let session_id =
        crate::runtime_context::tool_runtime_context(call).and_then(|context| context.session_id);
    let binding = decision.binding.clone();
    let interactive = crate::runtime_context::host(call).interactive;
    let allowed = consent_binding(call, home, decision, interactive, session_id).await?;
    anyhow::ensure!(allowed, "{denied}");
    Ok(binding)
}

pub async fn consent_binding(
    call: &gents_loop::tool::ToolCallEnvelope,
    home: &Path,
    decision: BindingDecision,
    interactive: bool,
    session_id: Option<String>,
) -> Result<bool> {
    use gents_session::plugin_approval::{ask, consent, Consent, Request, WAIT};

    let bounds = crate::runtime_context::tool_execution_bounds(call, WAIT);
    let deadline = bounds.deadline_at.context("approval deadline is missing")?;
    let remaining = deadline
        .signed_duration_since(chrono::Utc::now())
        .to_std()
        .unwrap_or_default();
    let approval = crate::runtime_context::host(call).approval;
    let approval = approval.as_ref();
    let mut request = Request::for_binding(decision.binding.clone(), session_id)
        .for_tool_call(crate::runtime_context::tool_call_doc_id(call));
    request.expires_at_ms = request
        .expires_at_ms
        .min(u64::try_from(deadline.timestamp_millis()).unwrap_or_default());
    let consent = async {
        let ensure_open = || -> Result<()> {
            anyhow::ensure!(
                !bounds.cancellation_token.is_cancelled(),
                "action cancelled while awaiting approval"
            );
            anyhow::ensure!(
                chrono::Utc::now() < deadline,
                "action approval exceeded the request deadline"
            );
            Ok(())
        };
        ensure_open()?;
        validate_binding(approval, home, &decision.binding).map_err(BindingError::into_anyhow)?;
        let route = context::resolve_review(approval, home, &decision, &request.id).await?;
        ensure_open()?;
        let allowed = match route {
            Route::Allow => true,
            Route::Deny => false,
            Route::Ask | Route::Review => match consent(interactive) {
                Consent::Deny => false,
                Consent::Ask => ask(approval, home, &request, remaining).await?,
            },
        };
        ensure_open()?;
        validate_binding(approval, home, &decision.binding).map_err(BindingError::into_anyhow)?;
        Ok(allowed)
    };
    nuclei::select! {
        biased;
        _ = bounds.cancellation_token.cancelled() => anyhow::bail!("action cancelled while awaiting approval"),
        result = nuclei::time::timeout(remaining, consent) => {
            result.context("action approval exceeded the request deadline")?
        }
    }
}

#[cfg(test)]
#[path = "workspace/context/review_tests.rs"]
mod review_tests;
