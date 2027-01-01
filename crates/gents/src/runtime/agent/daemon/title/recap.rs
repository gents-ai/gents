use anyhow::{Context, Result};
use gents_loop::provider_call::ProviderCall;
use gents_protocol::request_admission::RequestPurpose;
use gents_protocol::row::AgentRequest;
use gents_session::session::{self, recap_text, RecapNeed};
use nuclei::sync::watch;

use super::{
    managed_agent_access, AgentDaemon, AuxiliaryResult, AuxiliaryTask, TextAttempts,
    TextGeneration, TRACING_TARGET,
};

const RECAP_VISIBLE_MAX_TOKENS: u64 = 240;
/// A recap reads more than a title and writes sentences, and nothing waits on it.
const RECAP_MIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const RECAP_REQUEST_CONTENT: &str = "Recap the completed turn.";

pub(super) struct GeneratedRecap {
    text: String,
    turn: AgentRequest,
}

impl GeneratedRecap {
    /// The recap is optional presentation: a session that moved on or a failed
    /// write keeps the recap it had.
    pub(super) async fn store(
        self,
        access: &gents_store::config_client::ConfigAccess,
        request: &AgentRequest,
    ) {
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        match session::update_session_recap_with_source(access, &self.turn, &self.text, &at).await {
            Ok(true) => {}
            Ok(false) => tracing::debug!(
                target: TRACING_TARGET,
                request_id = %request.request_id,
                "session moved past the recapped turn; dropping its recap"
            ),
            Err(error) => tracing::warn!(
                target: TRACING_TARGET,
                request_id = %request.request_id,
                %error,
                "recap completed but the session recap update failed"
            ),
        }
    }
}

/// A reasoning-capable model keeps the configured output budget so reasoning
/// cannot starve the visible text.
fn recap_max_tokens(
    additional_params: Option<&serde_json::Value>,
    configured: Option<u64>,
) -> Option<u64> {
    if crate::turn::completion_factory::params_disable_reasoning(additional_params) {
        Some(RECAP_VISIBLE_MAX_TOKENS)
    } else {
        configured
    }
}

/// Writes the pending recap request for a completed `parent` that has a visible
/// reply, and reports whether one was written.
pub(super) async fn request_recap(
    node: &std::sync::Arc<defra_node::Node>,
    agent_identity: &dyn gents_store::identity::NodeIdentity,
    parent: &AgentRequest,
) -> Result<bool> {
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(&parent.agent_did)?,
        agent_identity,
    )?;
    match session::session_recap_need(&access, parent).await? {
        RecapNeed::Needed { .. } => {}
        RecapNeed::NoVisibleReply | RecapNeed::Superseded => return Ok(false),
        RecapNeed::SessionUnreadable => {
            tracing::warn!(
                target: TRACING_TARGET,
                session_id = %parent.session_id,
                "session row not readable for the recap; skipping it"
            );
            return Ok(false);
        }
    }
    let signer = agent_identity
        .managed_agent_signer()
        .context("recap request requires a managed Agent signer")?;
    gents_session::request::lifecycle::materialize::write_pending_auxiliary_request(
        node,
        parent,
        RequestPurpose::Recap,
        RECAP_REQUEST_CONTENT.to_owned(),
        None,
        &signer,
    )
    .await?;
    Ok(true)
}

impl AgentDaemon {
    /// After a turn completes with a visible reply, queue the recap of where
    /// the session stands. Never blocks or fails the turn.
    pub(in crate::runtime::agent::daemon) fn spawn_session_recap_generation(
        &self,
        request: &AgentRequest,
    ) {
        let node = std::sync::Arc::clone(&self.node);
        let parent = request.clone();
        let agent_identity = self.agent_config.agent_identity.clone();
        let Ok(service_work) = self
            .background_execution_registry
            .service_admission()
            .admit()
        else {
            return;
        };
        nuclei::spawn(Box::pin(async move {
            let _service_work = service_work;
            if let Err(error) = request_recap(&node, agent_identity.as_ref(), &parent).await {
                tracing::warn!(
                    target: TRACING_TARGET,
                    error = %error,
                    "failed to create owned session recap request"
                );
            }
        }))
        .detach();
    }
}

impl AuxiliaryTask {
    pub(super) async fn execute_recap(
        &self,
        request: &AgentRequest,
        parent: &AgentRequest,
        call: &ProviderCall,
        shutdown: watch::Receiver<bool>,
        interrupt_rx: &mut watch::Receiver<
            Option<gents_session::request::interrupt::InterruptIntent>,
        >,
    ) -> Result<AuxiliaryResult> {
        let preparation = async {
            let access = managed_agent_access(&self.node, &self.agent_config, &request.agent_did)?;
            let previous = match session::session_recap_need(&access, parent).await? {
                RecapNeed::Needed { previous } => previous,
                RecapNeed::NoVisibleReply | RecapNeed::Superseded => return Ok(None),
                RecapNeed::SessionUnreadable => {
                    tracing::warn!(
                        target: TRACING_TARGET,
                        session_id = %request.session_id,
                        "session row not readable for the recap; skipping it"
                    );
                    return Ok(None);
                }
            };
            let history = session::load_recent_sequenced_history_on(
                &access,
                &request.session_id,
                &request.node_did,
                parent.requester_did.as_deref(),
                recap_text::HISTORY_WINDOW,
            )
            .await?;
            let turns = recap_text::recap_turns(&history);
            if turns.is_empty() {
                return Ok(None);
            }
            let prompt = recap_text::generation_prompt(
                previous.as_ref().map(|recap| recap.text.as_str()),
                &turns,
            );
            let mut config = crate::turn::completion_factory::loop_config(
                &self.agent_config,
                recap_text::GENERATION_PREAMBLE.to_owned(),
                0,
                gents_inference::rendered_request::CaptureScopeKind::Recap,
            );
            crate::claude_request_context::apply(
                &mut config,
                crate::claude_request_context::for_request(
                    &gents_store::config_client::ConfigAccess::local(self.node.clone()),
                    &self.agent_config,
                    request,
                    gents_claude::origin::Kind::OneShot,
                )
                .await?
                .as_ref(),
            )?;
            config.max_tokens =
                recap_max_tokens(config.additional_params.as_ref(), config.max_tokens);
            config.max_turns = 1;
            config.retry_policy = gents_loop::completion_retry::CompletionRetryPolicy {
                max_rate_limit_wait: config.retry_policy.max_rate_limit_wait,
                ..gents_loop::completion_retry::CompletionRetryPolicy::no_retry()
            };
            config.aggregate_token_budget =
                crate::turn::completion_factory::aggregate_token_budget_for_request(
                    &access, request,
                )
                .await?;
            Ok::<_, anyhow::Error>(Some((prompt, config)))
        };
        let Some(prepared) =
            super::super::request::prepare_unless_interrupted(interrupt_rx, preparation).await
        else {
            return Ok(AuxiliaryResult::Interrupted);
        };
        let Some((prompt, config)) = prepared? else {
            return Ok(AuxiliaryResult::Skipped);
        };
        match self
            .generate_text(
                TextGeneration {
                    label: "recap",
                    timeout: self.agent_config.title_timeout.max(RECAP_MIN_TIMEOUT),
                    request_id: &request.request_id,
                    prompt: &prompt,
                    config,
                    call,
                },
                shutdown,
                interrupt_rx,
            )
            .await?
        {
            TextAttempts::Interrupted => Ok(AuxiliaryResult::Interrupted),
            TextAttempts::Exhausted(error) => Err(error.context("recap inference failed")),
            TextAttempts::Text(raw) => match recap_text::generated_recap(&raw) {
                Some(text) => Ok(AuxiliaryResult::Recapped(Box::new(GeneratedRecap {
                    text,
                    turn: parent.clone(),
                }))),
                None => {
                    tracing::warn!(
                        target: TRACING_TARGET,
                        request_id = %request.request_id,
                        "recap model returned no usable text; keeping the previous recap"
                    );
                    Ok(AuxiliaryResult::Skipped)
                }
            },
        }
    }
}
