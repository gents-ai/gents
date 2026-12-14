use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_inference::resolved::visibility::ConfigurationVisibilityError;
use gents_inference::resolved::{MaxTurnsProvenance, ResolvedAgent, ResolvedConfiguration};
use gents_loop::claude_messages_body::ClaudeRequestContext;
use gents_loop::loop_stream::{
    AdoptedTurnSettings, ProviderConfigurationGuard, ProviderConfigurationGuardError,
    TurnSelectionRefresh,
};
use gents_protocol::row::AgentRequest;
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
    retained_visible: bool,
    admitted_inference_visible: bool,
    publication: Publication,
    replacement_inference_visible: bool,
    compatible: bool,
    expired: bool,
) -> Action {
    if !retained_visible {
        Action::Pause
    } else if admitted_inference_visible {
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
                if replacement_inference_visible {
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
    staged_settings: Option<(AdoptedTurnSettings, MaxTurnsProvenance)>,
}

/// Tracks one in-flight request's configuration selection across turns so a
/// profile switch never fails a running turn, retained non-inference documents
/// (Context/Tools/Skills/Compaction) remain checked until rebound, and genuine
/// unavailability pauses in a resumable state instead of failing.
pub(super) struct InFlightSelection {
    agent_did: String,
    active_snapshots: Option<ActiveSnapshots>,
    admitted: Arc<ResolvedAgent>,
    request: AgentRequest,
    claude_context: OnceLock<Option<ClaudeRequestContext>>,
    state: nuclei::sync::Mutex<BoundSelection>,
    current_max_turns_provenance: std::sync::Mutex<MaxTurnsProvenance>,
    wait_bound: Duration,
    request_deadline: Option<DateTime<Utc>>,
    request_token: CancellationToken,
    shutdown: watch::Receiver<bool>,
}

impl InFlightSelection {
    pub(super) fn new(
        admitted: Arc<ResolvedAgent>,
        request: AgentRequest,
        slot_generation: u64,
        active_snapshots: Option<ActiveSnapshots>,
        request_deadline: Option<DateTime<Utc>>,
        request_token: CancellationToken,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        let agent_did = admitted.agent_did.clone();
        let configuration = admitted.configuration.clone();
        let max_turns_provenance = admitted.max_turns_provenance;
        Self {
            agent_did,
            active_snapshots,
            admitted,
            request,
            claude_context: OnceLock::new(),
            state: nuclei::sync::Mutex::new(BoundSelection {
                generation: slot_generation,
                configuration,
                staged_settings: None,
            }),
            current_max_turns_provenance: std::sync::Mutex::new(max_turns_provenance),
            wait_bound: SELECTION_REFRESH_WAIT,
            request_deadline,
            request_token,
            shutdown,
        }
    }

    pub(super) fn set_claude_context(&self, context: Option<ClaudeRequestContext>) {
        let _ = self.claude_context.set(context);
    }

    fn claude_context(&self) -> Option<&ClaudeRequestContext> {
        self.claude_context.get().and_then(Option::as_ref)
    }

    pub(super) fn max_turns_provenance(&self) -> MaxTurnsProvenance {
        *self
            .current_max_turns_provenance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_max_turns_provenance(&self, provenance: MaxTurnsProvenance) {
        *self
            .current_max_turns_provenance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = provenance;
    }

    /// Synchronizes retained non-inference documents after `ToolRebinding`
    /// rebuilds tools and preamble from `agent`. If the same reconciled
    /// snapshot also switched the Agent's inference profile, preserves the
    /// compatible inference adoption so the next turn boundary applies it.
    pub(super) async fn sync_rebound_tools(&self, generation: u64, agent: &Arc<ResolvedAgent>) {
        let mut bound = self.state.lock().await;
        if generation < bound.generation {
            return;
        }
        bound.configuration = replace_retained(&bound.configuration, &agent.configuration);
        if main_inference_changed(&bound.configuration, &agent.configuration) {
            bound.configuration =
                replace_main_inference(&bound.configuration, &agent.configuration);
            if compatible_provider_execution(&self.admitted, agent) {
                if let Ok(settings) =
                    crate::turn::completion_factory::adopted_turn_settings_for_request(
                        agent,
                        &self.request,
                        self.claude_context(),
                    )
                {
                    bound.staged_settings = Some((settings, agent.max_turns_provenance));
                }
            } else {
                bound.staged_settings = None;
            }
        }
        bound.generation = generation;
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
        let retained_visible = check_retained(&bound.configuration).await?;
        let admitted_inference_visible = if retained_visible {
            check_main_inference(&bound.configuration).await?
        } else {
            false
        };
        match decide(
            retained_visible,
            admitted_inference_visible,
            Publication::Older,
            false,
            false,
            false,
        ) {
            Action::Keep => {
                if at_turn_boundary {
                    if let Some((settings, provenance)) = bound.staged_settings.take() {
                        self.set_max_turns_provenance(provenance);
                        return Ok(Some(settings));
                    }
                }
                return Ok(None);
            }
            Action::Pause => {
                tracing::warn!(
                    agent_did = %self.agent_did,
                    bound_generation = bound.generation,
                    "retained non-inference configuration is unavailable; pausing in resumable state"
                );
                return Err(ConfigurationVisibilityError::Unavailable);
            }
            Action::Wait | Action::Adopt | Action::DrainAdmitted => {}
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
            let retained_visible = check_retained(&bound.configuration).await?;
            let snapshot = snapshots.borrow_and_update().clone();
            let (publication, replacement) = observe(&snapshot, bound.generation, &self.agent_did);
            let (replacement_inference_visible, compatible) = match replacement {
                Some(agent) if retained_visible => (
                    check_main_inference(&agent.configuration).await?,
                    compatible_provider_execution(&self.admitted, agent),
                ),
                _ => (false, false),
            };
            let expired = nuclei::time::Instant::now() >= deadline
                || self.request_token.is_cancelled()
                || *shutdown.borrow();
            match decide(
                retained_visible,
                false,
                publication,
                replacement_inference_visible,
                compatible,
                expired,
            ) {
                Action::Keep => {
                    if at_turn_boundary {
                        if let Some((settings, provenance)) = bound.staged_settings.take() {
                            self.set_max_turns_provenance(provenance);
                            return Ok(Some(settings));
                        }
                    }
                    return Ok(None);
                }
                Action::Adopt => {
                    let agent = replacement.expect("adopt requires a runnable replacement");
                    let settings =
                        match crate::turn::completion_factory::adopted_turn_settings_for_request(
                            agent,
                            &self.request,
                            self.claude_context(),
                        ) {
                            Ok(settings) => settings,
                            Err(error) => {
                                tracing::warn!(
                                    agent_did = %self.agent_did,
                                    generation = snapshot.generation,
                                    %error,
                                    "replacement profile settings could not be built; pausing in resumable state"
                                );
                                return Err(ConfigurationVisibilityError::Unavailable);
                            }
                        };
                    tracing::info!(
                        agent_did = %self.agent_did,
                        from_generation = bound.generation,
                        to_generation = snapshot.generation,
                        profile_id = ?agent.profile_id,
                        "in-flight request adopted compatible replacement inference configuration"
                    );
                    bound.generation = snapshot.generation;
                    bound.configuration =
                        replace_main_inference(&bound.configuration, &agent.configuration);
                    if at_turn_boundary {
                        bound.staged_settings = None;
                        self.set_max_turns_provenance(agent.max_turns_provenance);
                        return Ok(Some(settings));
                    }
                    bound.staged_settings = Some((settings, agent.max_turns_provenance));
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
                    bound.configuration =
                        replace_main_inference(&bound.configuration, &agent.configuration);
                    bound.staged_settings = None;
                    return Ok(None);
                }
                Action::Pause => {
                    tracing::warn!(
                        agent_did = %self.agent_did,
                        bound_generation = bound.generation,
                        active_generation = snapshot.generation,
                        retained_visible,
                        ?publication,
                        replacement_inference_visible,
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

async fn check_retained(
    configuration: &ResolvedConfiguration,
) -> Result<bool, ConfigurationVisibilityError> {
    match configuration {
        ResolvedConfiguration::Static => Ok(true),
        ResolvedConfiguration::Documents(selection) => match selection.check_retained().await {
            Ok(()) => Ok(true),
            Err(ConfigurationVisibilityError::Unavailable) => Ok(false),
            Err(error) => Err(error),
        },
    }
}

async fn check_main_inference(
    configuration: &ResolvedConfiguration,
) -> Result<bool, ConfigurationVisibilityError> {
    match configuration {
        ResolvedConfiguration::Static => Ok(true),
        ResolvedConfiguration::Documents(selection) => {
            match selection.check_main_inference().await {
                Ok(()) => Ok(true),
                Err(ConfigurationVisibilityError::Unavailable) => Ok(false),
                Err(error) => Err(error),
            }
        }
    }
}

fn replace_main_inference(
    current: &ResolvedConfiguration,
    replacement: &ResolvedConfiguration,
) -> ResolvedConfiguration {
    match (current, replacement) {
        (ResolvedConfiguration::Documents(cur), ResolvedConfiguration::Documents(rep)) => {
            ResolvedConfiguration::Documents(cur.replace_main_inference_from(rep))
        }
        _ => replacement.clone(),
    }
}

fn replace_retained(
    current: &ResolvedConfiguration,
    replacement: &ResolvedConfiguration,
) -> ResolvedConfiguration {
    match (current, replacement) {
        (ResolvedConfiguration::Documents(cur), ResolvedConfiguration::Documents(rep)) => {
            ResolvedConfiguration::Documents(cur.replace_retained_from(rep))
        }
        _ => replacement.clone(),
    }
}

fn main_inference_changed(
    current: &ResolvedConfiguration,
    replacement: &ResolvedConfiguration,
) -> bool {
    match (current, replacement) {
        (ResolvedConfiguration::Documents(cur), ResolvedConfiguration::Documents(rep)) => {
            cur.main_inference_doc_ids() != rep.main_inference_doc_ids()
        }
        _ => false,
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
                i.retained_visible,
                i.admitted_inference_visible,
                i.publication,
                i.replacement_inference_visible,
                i.compatible,
                i.expired,
            )
        });
    }

    fn test_request(agent_did: &str, request_id: &str) -> AgentRequest {
        AgentRequest {
            retry_parent_request_doc_id: None,
            purpose: gents_protocol::request_admission::RequestPurpose::Normal,
            doc_id: format!("doc-{request_id}"),
            request_id: request_id.to_owned(),
            node_did: "did:test:test".to_owned(),
            requester_did: None,
            agent_did: agent_did.to_owned(),
            session_id: format!("session-{request_id}"),
            content: "hello".to_owned(),
            max_total_tokens: None,
            input: Default::default(),
            execution_origin: None,
            created_at: "2026-04-09T00:00:00Z".to_owned(),
            deadline: None,
            execution_generation: None,
            execution_lease_expires_at: None,
            execution_lease_secs: None,
            executed_model_name: None,
            executed_reasoning_effort: None,
            executed_service_tier: None,
            executed_inference_profile_id: None,
            executed_runtime_generation: None,
            request_hop: 0,
            interrupt_generation: None,
            caused_by_parent_request_id: None,
            caused_by_parent_request_doc_id: None,
            caused_by_parent_tool_call_id: None,
            caused_by_parent_tool_call_doc_id: None,
            caused_by_trigger_id: None,
            caused_by_trigger_kind: None,
            caused_by_source_doc_id: None,
            caused_by_correlation: None,
            caused_by_trigger_context: None,
            workspace_id: None,
            workspace_owner_node_did: None,
            workspace_authority: None,
            workspace_seal_hash: None,
        }
    }

    #[test]
    fn adopted_turn_settings_preserve_request_scoped_openai_and_claude_params() {
        use gents_claude::origin::{Cause, Kind, Origin};
        use gents_inference::backends::provider::BackendProviderKind;
        use gents_loop::claude_messages_body::{ClaudeRequestContext, CLAUDE_REQUEST_PARAM};
        use gents_loop::openai_wire::OpenAiWireApi;

        let mut configured = crate::runtime::agent::PendingAgent::new("general")
            .build_with_identity_for_test(gents_store::test_support::test_identity(
                "adopted-params-test",
            ));
        let agent = Arc::make_mut(&mut configured.agent);
        agent.backend_provider_kind = BackendProviderKind::OpenAiCompatible;
        agent.openai_wire_api = OpenAiWireApi::Responses;
        agent.backend_endpoint = "https://api.openai.com/v1".to_owned();
        agent.model_name = "gpt-5".to_owned();
        agent.max_turns = 42;
        let request = test_request(&agent.agent_did, "adopted-params-req");

        let openai_settings = crate::turn::completion_factory::adopted_turn_settings_for_request(
            agent, &request, None,
        )
        .unwrap();
        assert_eq!(openai_settings.max_turns, 42);
        let cache_key = openai_settings
            .additional_params
            .as_ref()
            .and_then(|params| params.get("prompt_cache_key"))
            .and_then(serde_json::Value::as_str);
        assert!(
            cache_key.is_some_and(|key| !key.is_empty()),
            "OpenAI prompt_cache_key must survive profile adoption: {:?}",
            openai_settings.additional_params
        );

        agent.backend_provider_kind = BackendProviderKind::ClaudeCliSubscription;
        let claude_ctx = ClaudeRequestContext {
            origin: Origin {
                cause: Cause::Client,
                root_client: true,
                scheduled: false,
                kind: Kind::Turn,
                appends_system_prompt: false,
            },
            session_key: "sess-claude".to_owned(),
            prompt_key: "prompt-claude".to_owned(),
            parent_session_id: None,
            agent: None,
        };
        let claude_settings = crate::turn::completion_factory::adopted_turn_settings_for_request(
            agent,
            &request,
            Some(&claude_ctx),
        )
        .unwrap();
        assert!(
            claude_settings
                .additional_params
                .as_ref()
                .and_then(|params| params.get(CLAUDE_REQUEST_PARAM))
                .is_some(),
            "Claude request context must survive profile adoption: {:?}",
            claude_settings.additional_params
        );
    }

    #[nuclei::test]
    async fn tool_rebinding_sync_stages_compatible_inference_settings_and_provenance() {
        use gents_inference::resolved::{SelectedConfiguration, SelectedConfigurationDocument};
        use gents_store::collection::Collection;

        let signed = gents_documents::test_support::SignedHome::enroll(
            crate::support::trial_store("in-flight-rebind-sync").await,
            "in-flight-rebind-sync",
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed).await;
        let agent_identity = gents_store::identity::resolve_agent_identity(
            signed.store.node_identity.as_ref(),
            &binding,
        )
        .unwrap();
        let actor = identity::Did::new(agent_identity.did()).unwrap();
        let make_agent =
            |profile_doc_id: &str, max_turns: usize, provenance: MaxTurnsProvenance| {
                let mut configured = crate::runtime::agent::PendingAgent::new("general")
                    .build_with_identity_for_test(gents_store::test_support::test_identity(
                        "in-flight-rebind-sync",
                    ));
                let agent = Arc::make_mut(&mut configured.agent);
                agent.agent_did = binding.agent_did.clone();
                agent.max_turns = max_turns;
                agent.max_turns_provenance = provenance;
                agent.configuration = ResolvedConfiguration::Documents(SelectedConfiguration::new(
                    signed.node.clone(),
                    actor.clone(),
                    vec![
                        SelectedConfigurationDocument {
                            collection: Collection::Agent,
                            version: "v1".to_owned(),
                            doc_id: "agent-doc".to_owned(),
                            logical_id: None,
                        },
                        SelectedConfigurationDocument {
                            collection: Collection::InferenceProfile,
                            version: "v1".to_owned(),
                            doc_id: profile_doc_id.to_owned(),
                            logical_id: None,
                        },
                    ],
                ));
                configured.agent
            };

        let admitted = make_agent("profile-old", 10, MaxTurnsProvenance::Default);
        let replacement = make_agent("profile-new", 35, MaxTurnsProvenance::ExecutionProfile);
        let request = test_request(&binding.agent_did, "rebind-sync-req");
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let selection = Arc::new(InFlightSelection::new(
            admitted,
            request,
            1,
            None,
            None,
            CancellationToken::new(),
            shutdown_rx,
        ));
        assert_eq!(
            selection.max_turns_provenance(),
            MaxTurnsProvenance::Default
        );

        selection.sync_rebound_tools(2, &replacement).await;
        let staged = selection.state.lock().await.staged_settings.take().expect(
            "compatible inference switch in the same tool-rebinding snapshot must be staged",
        );
        assert_eq!(staged.0.max_turns, 35);
        assert_eq!(staged.1, MaxTurnsProvenance::ExecutionProfile);
        selection.set_max_turns_provenance(staged.1);
        assert_eq!(
            selection.max_turns_provenance(),
            MaxTurnsProvenance::ExecutionProfile
        );

        signed.node.shutdown().await.unwrap();
    }
}
