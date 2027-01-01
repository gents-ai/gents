use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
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

pub(super) struct ReconcileDetachedSurfaceRequest {
    pub(super) bound_generation: u64,
    pub(super) bound_configuration: ResolvedConfiguration,
    pub(super) deadline: nuclei::time::Instant,
    pub(super) request_token: CancellationToken,
    pub(super) shutdown: watch::Receiver<bool>,
}

pub(super) type DetachedSurfaceReconciler = Arc<
    dyn Fn(
            ReconcileDetachedSurfaceRequest,
        ) -> BoxFuture<'static, Result<bool, ConfigurationVisibilityError>>
        + Send
        + Sync,
>;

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
    Wait,
    Pause,
}

/// Lean `RuntimeReconcile.InFlightSelection.decide`.
pub(in crate::runtime::agent) fn decide(
    retained_visible: bool,
    admitted_inference_visible: bool,
    publication: Publication,
    replacement_inference_visible: bool,
    replacement_current: bool,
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
                if replacement_inference_visible && replacement_current {
                    if compatible {
                        Action::Adopt
                    } else {
                        Action::Pause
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
    detached_surface_reconciler: OnceLock<DetachedSurfaceReconciler>,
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
            detached_surface_reconciler: OnceLock::new(),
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

    pub(super) fn set_detached_surface_reconciler(&self, reconciler: DetachedSurfaceReconciler) {
        let _ = self.detached_surface_reconciler.set(reconciler);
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

    pub(super) fn profile_context(
        &self,
    ) -> (
        Option<String>,
        Option<gents_documents::inference_defaults::ReasoningEffort>,
        String,
    ) {
        (
            self.admitted.profile_id.clone(),
            self.admitted.sampling.reasoning_effort,
            self.admitted.model_name.clone(),
        )
    }

    pub(super) fn set_max_turns_provenance(&self, provenance: MaxTurnsProvenance) {
        *self
            .current_max_turns_provenance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = provenance;
    }

    /// Synchronizes only the retained documents that `ToolRebinding` actually
    /// rebuilds (tools, skills, and preamble from `agent`), keeping the pinned
    /// compactor's `Compaction` and summary-provider documents untouched. If
    /// the same reconciled snapshot also switched the Agent's main inference
    /// profile compatibly, stages the replacement settings so the next turn
    /// boundary applies them; incompatible switches are left untouched so the
    /// turn boundary pauses rather than dispatching to a revoked execution.
    pub(super) async fn sync_rebound_tools(&self, generation: u64, agent: &Arc<ResolvedAgent>) {
        let mut bound = self.state.lock().await;
        if generation < bound.generation {
            return;
        }
        bound.configuration = replace_rebound_tools(&bound.configuration, &agent.configuration);
        if main_inference_changed(&bound.configuration, &agent.configuration) {
            if compatible_provider_execution(&self.admitted, agent) {
                bound.configuration =
                    replace_main_inference(&bound.configuration, &agent.configuration);
                if let Ok((settings, provenance)) =
                    crate::turn::completion_factory::adopted_turn_settings_for_request(
                        agent,
                        &self.request,
                        self.claude_context(),
                    )
                {
                    bound.staged_settings = Some((settings, provenance));
                }
                bound.generation = generation;
            } else {
                bound.staged_settings = None;
            }
        } else {
            bound.generation = generation;
        }
    }

    /// Validates and builds compatible adopted turn settings before committing
    /// a detached-surface reconciliation so settings failures fail closed.
    pub(super) fn prepare_reconciled_settings(
        &self,
        bound_configuration: &ResolvedConfiguration,
        agent: &Arc<ResolvedAgent>,
    ) -> Result<Option<(AdoptedTurnSettings, MaxTurnsProvenance)>, ()> {
        if !main_inference_changed(bound_configuration, &agent.configuration)
            || !compatible_provider_execution(&self.admitted, agent)
        {
            return Ok(None);
        }
        match crate::turn::completion_factory::adopted_turn_settings_for_request(
            agent,
            &self.request,
            self.claude_context(),
        ) {
            Ok(adopted) => Ok(Some(adopted)),
            Err(error) => {
                tracing::warn!(
                    agent_did = %self.agent_did,
                    %error,
                    "reconciled replacement profile settings could not be built; pausing in resumable state"
                );
                Err(())
            }
        }
    }

    /// Atomically commits a detached-surface reconciliation once tool rebuilding
    /// and any compatible settings construction have already succeeded. Returns
    /// the resulting `bound.generation`.
    pub(super) async fn commit_reconciled_tools(
        &self,
        generation: u64,
        agent: &Arc<ResolvedAgent>,
        prepared_settings: Option<(AdoptedTurnSettings, MaxTurnsProvenance)>,
    ) -> u64 {
        let mut bound = self.state.lock().await;
        if generation < bound.generation {
            return bound.generation;
        }
        bound.configuration = replace_rebound_tools(&bound.configuration, &agent.configuration);
        if main_inference_changed(&bound.configuration, &agent.configuration) {
            if compatible_provider_execution(&self.admitted, agent) {
                bound.configuration =
                    replace_main_inference(&bound.configuration, &agent.configuration);
                bound.staged_settings = prepared_settings;
                bound.generation = generation;
            } else {
                bound.staged_settings = None;
            }
        } else {
            bound.generation = generation;
        }
        bound.generation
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
        let mut retained_visible = check_retained(&bound.configuration).await?;
        if !retained_visible && at_turn_boundary {
            if let Some(reconciler) = self.detached_surface_reconciler.get().cloned() {
                if has_datastore_tool_surfaces(&bound.configuration)
                    && check_retained_excluding_datastore_surfaces(&bound.configuration).await?
                {
                    let request = ReconcileDetachedSurfaceRequest {
                        bound_generation: bound.generation,
                        bound_configuration: bound.configuration.clone(),
                        deadline: wait_deadline(self.wait_bound, self.request_deadline),
                        request_token: self.request_token.clone(),
                        shutdown: self.shutdown.clone(),
                    };
                    drop(bound);
                    let reconciled = reconciler(request).await?;
                    bound = self.state.lock().await;
                    if reconciled {
                        retained_visible = check_retained(&bound.configuration).await?;
                    }
                }
            }
        }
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
            Action::Wait | Action::Adopt => {}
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
            let (replacement_inference_visible, replacement_current, compatible) = match replacement
            {
                Some(agent) if retained_visible => {
                    let (visible, current) =
                        check_replacement_current(&agent.configuration).await?;
                    (
                        visible,
                        current,
                        compatible_provider_execution(&self.admitted, agent),
                    )
                }
                _ => (false, false, false),
            };
            let expired = nuclei::time::Instant::now() >= deadline
                || self.request_token.is_cancelled()
                || *shutdown.borrow();
            match decide(
                retained_visible,
                false,
                publication,
                replacement_inference_visible,
                replacement_current,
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
                    let (settings, provenance) =
                        match crate::turn::completion_factory::adopted_turn_settings_for_request(
                            agent,
                            &self.request,
                            self.claude_context(),
                        ) {
                            Ok(adopted) => adopted,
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
                        self.set_max_turns_provenance(provenance);
                        return Ok(Some(settings));
                    }
                    bound.staged_settings = Some((settings, provenance));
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
                        replacement_current,
                        compatible,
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

pub(super) async fn check_retained(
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

async fn check_retained_excluding_datastore_surfaces(
    configuration: &ResolvedConfiguration,
) -> Result<bool, ConfigurationVisibilityError> {
    match configuration {
        ResolvedConfiguration::Static => Ok(true),
        ResolvedConfiguration::Documents(selection) => {
            match selection
                .check_retained_excluding_datastore_surfaces()
                .await
            {
                Ok(()) => Ok(true),
                Err(ConfigurationVisibilityError::Unavailable) => Ok(false),
                Err(error) => Err(error),
            }
        }
    }
}

fn has_datastore_tool_surfaces(configuration: &ResolvedConfiguration) -> bool {
    match configuration {
        ResolvedConfiguration::Static => false,
        ResolvedConfiguration::Documents(selection) => selection.has_datastore_tool_surfaces(),
    }
}

pub(super) fn same_retained_non_surface_roots(
    current: &ResolvedConfiguration,
    replacement: &ResolvedConfiguration,
) -> bool {
    match (current, replacement) {
        (ResolvedConfiguration::Documents(cur), ResolvedConfiguration::Documents(rep)) => {
            cur.same_retained_non_surface_roots(rep)
        }
        (ResolvedConfiguration::Static, ResolvedConfiguration::Static) => true,
        _ => false,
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

pub(super) async fn check_replacement_current(
    configuration: &ResolvedConfiguration,
) -> Result<(bool, bool), ConfigurationVisibilityError> {
    match configuration {
        ResolvedConfiguration::Static => Ok((true, true)),
        ResolvedConfiguration::Documents(selection) => match selection.check_current().await {
            Ok(current) => Ok((true, current)),
            Err(ConfigurationVisibilityError::Unavailable) => Ok((false, false)),
            Err(error) => Err(error),
        },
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

pub(super) fn replace_rebound_tools(
    current: &ResolvedConfiguration,
    replacement: &ResolvedConfiguration,
) -> ResolvedConfiguration {
    match (current, replacement) {
        (ResolvedConfiguration::Documents(cur), ResolvedConfiguration::Documents(rep)) => {
            ResolvedConfiguration::Documents(cur.replace_rebound_tools_from(rep))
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

pub(super) fn observe<'a>(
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
                i.replacement_current,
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
            max_turns: None,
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

        let (openai_settings, _) =
            crate::turn::completion_factory::adopted_turn_settings_for_request(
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
        let (claude_settings, _) =
            crate::turn::completion_factory::adopted_turn_settings_for_request(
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

    #[nuclei::test]
    async fn tool_rebinding_sync_preserves_pinned_compaction_and_summary_documents() {
        use gents_inference::resolved::{SelectedConfiguration, SelectedConfigurationDocument};
        use gents_store::collection::Collection;

        let signed = gents_documents::test_support::SignedHome::enroll(
            crate::support::trial_store("in-flight-rebind-summary").await,
            "in-flight-rebind-summary",
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed).await;
        let agent_identity = gents_store::identity::resolve_agent_identity(
            signed.store.node_identity.as_ref(),
            &binding,
        )
        .unwrap();
        let actor = identity::Did::new(agent_identity.did()).unwrap();
        let make_agent = |tools_doc: &str,
                          compaction_doc: &str,
                          summary_profile_doc: &str,
                          main_profile_doc: &str,
                          model_name: &str| {
            let mut configured = crate::runtime::agent::PendingAgent::new("general")
                .build_with_identity_for_test(gents_store::test_support::test_identity(
                    "in-flight-rebind-summary",
                ));
            let agent = Arc::make_mut(&mut configured.agent);
            agent.agent_did = binding.agent_did.clone();
            agent.model_name = model_name.to_owned();
            agent.configuration = ResolvedConfiguration::Documents(
                SelectedConfiguration::new(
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
                            collection: Collection::Tools,
                            version: "v1".to_owned(),
                            doc_id: tools_doc.to_owned(),
                            logical_id: None,
                        },
                        SelectedConfigurationDocument {
                            collection: Collection::Compaction,
                            version: "v1".to_owned(),
                            doc_id: compaction_doc.to_owned(),
                            logical_id: None,
                        },
                        SelectedConfigurationDocument {
                            collection: Collection::InferenceProfile,
                            version: "v1".to_owned(),
                            doc_id: summary_profile_doc.to_owned(),
                            logical_id: None,
                        },
                        SelectedConfigurationDocument {
                            collection: Collection::InferenceProfile,
                            version: "v1".to_owned(),
                            doc_id: main_profile_doc.to_owned(),
                            logical_id: None,
                        },
                    ],
                )
                .with_summary_inference_doc_ids(vec![summary_profile_doc.to_owned()]),
            );
            configured.agent
        };

        let admitted = make_agent(
            "tools-old",
            "compaction-old",
            "summary-profile-old",
            "main-profile-old",
            "default",
        );
        // Replacement updates tools, compaction, summary profile, AND switches
        // to an incompatible main model.
        let replacement = make_agent(
            "tools-new",
            "compaction-new",
            "summary-profile-new",
            "main-profile-new",
            "other-model",
        );
        let request = test_request(&binding.agent_did, "rebind-summary-req");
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

        selection.sync_rebound_tools(2, &replacement).await;
        let bound = selection.state.lock().await;
        let ResolvedConfiguration::Documents(selected) = &bound.configuration else {
            panic!("expected document-backed configuration");
        };
        let doc_ids: Vec<&str> = selected
            .documents
            .iter()
            .map(|doc| doc.doc_id.as_str())
            .collect();
        assert!(
            doc_ids.contains(&"tools-new") && !doc_ids.contains(&"tools-old"),
            "rebound tools document must update: {doc_ids:?}"
        );
        assert!(
            doc_ids.contains(&"compaction-old") && !doc_ids.contains(&"compaction-new"),
            "pinned Compaction document must stay untouched when compactor is not rebuilt: {doc_ids:?}"
        );
        assert!(
            doc_ids.contains(&"summary-profile-old") && !doc_ids.contains(&"summary-profile-new"),
            "pinned summary inference document must stay untouched when compactor is not rebuilt: {doc_ids:?}"
        );
        assert_eq!(
            selected.summary_inference_doc_ids,
            vec!["summary-profile-old".to_owned()],
            "summary_inference_doc_ids must remain pinned to the retained compactor"
        );
        assert!(
            doc_ids.contains(&"main-profile-old") && !doc_ids.contains(&"main-profile-new"),
            "incompatible main inference profile must not be swapped by tool rebinding: {doc_ids:?}"
        );
        drop(bound);

        signed.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn in_flight_selection_waits_for_current_replacement_after_in_place_edit() {
        use gents_inference::resolved::{SelectedConfiguration, SelectedConfigurationDocument};
        use gents_store::collection::Collection;

        let signed = gents_documents::test_support::SignedHome::enroll(
            crate::support::trial_store("in-flight-currency").await,
            "in-flight-currency",
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed).await;
        let agent_identity = gents_store::identity::resolve_agent_identity(
            signed.store.node_identity.as_ref(),
            &binding,
        )
        .unwrap();
        let actor = identity::Did::new(agent_identity.did()).unwrap();
        let node_did = signed.node_did().to_owned();

        // Create a real backend + execution + profile and point the Agent at it
        // through desired-state apply so DefraDB grants real `selected_by` ACP
        // visibility on `exec-currency-test`.
        let apply_docs = |docs: Vec<(Collection, serde_json::Value)>| {
            gents_documents::DesiredStateApplyPlan::new(
                docs.into_iter()
                    .map(
                        |(collection, value)| gents_documents::DesiredStateApplyDocument {
                            collection,
                            add: value.clone(),
                            update: value,
                        },
                    )
                    .collect(),
            )
            .unwrap()
        };
        let initial_plan = apply_docs(vec![
            (
                Collection::InferenceBackend,
                serde_json::json!({
                    "node_did": node_did,
                    "backend_id": "backend-currency-test",
                    "name": "Currency test backend",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": "http://127.0.0.1:1/v1",
                    "enabled": true,
                    "auth": {"kind": "unauthenticated"},
                }),
            ),
            (
                Collection::InferenceExecution,
                serde_json::json!({
                    "node_did": node_did,
                    "execution_id": "exec-currency-test",
                    "max_turns": 15,
                }),
            ),
            (
                Collection::InferenceProfile,
                serde_json::json!({
                    "node_did": node_did,
                    "profile_id": "profile-currency-test",
                    "backend_id": "backend-currency-test",
                    "model_name": "default",
                    "execution_id": "exec-currency-test",
                }),
            ),
            (
                Collection::Agent,
                serde_json::json!({
                    "node_did": node_did,
                    "agent_did": binding.agent_did,
                    "creation_nonce": binding.creation_nonce,
                    "display_name": "general",
                    "inference_profile_id": "profile-currency-test",
                    "enabled": true,
                }),
            ),
        ]);
        signed
            .user_access
            .transact_write("in_flight_currency.create_exec", |txn| {
                let initial_plan = initial_plan.clone();
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        &initial_plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();

        // Read the real Agent and InferenceExecution documents and composite CIDs.
        let agent_query = format!(
            "{{ Agent(filter: {{agent_did: {{_eq: \"{}\"}}}}) {{ _docID _version {{ cid height fieldName }} }} }}",
            gents_store::graphql::escape_graphql_string(&binding.agent_did)
        );
        let agent_resp = signed.user_access.execute(&agent_query).await.unwrap();
        let agent_row = &agent_resp["data"]["Agent"][0];
        let agent_doc_id = agent_row["_docID"].as_str().unwrap().to_owned();
        let agent_version =
            gents_store::graphql::document_composite_version(agent_row, "in_flight_currency_test")
                .unwrap()
                .unwrap()
                .cid;

        let exec_query = "{ InferenceExecution(filter: {execution_id: {_eq: \"exec-currency-test\"}}) { _docID _version { cid height fieldName } } }";
        let exec_resp_v1 = signed.user_access.execute(exec_query).await.unwrap();
        let exec_doc_id = exec_resp_v1["data"]["InferenceExecution"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let exec_version_v1 = gents_store::graphql::document_composite_version(
            &exec_resp_v1["data"]["InferenceExecution"][0],
            "in_flight_currency_test",
        )
        .unwrap()
        .unwrap()
        .cid;

        // Edit the execution document in place so v1 is now stale in DefraDB.
        let edit_plan = apply_docs(vec![(
            Collection::InferenceExecution,
            serde_json::json!({
                "node_did": node_did,
                "execution_id": "exec-currency-test",
                "max_turns": 44,
            }),
        )]);
        signed
            .user_access
            .transact_write("in_flight_currency.edit_exec", |txn| {
                let edit_plan = edit_plan.clone();
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        &edit_plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        let exec_resp_v2 = signed.user_access.execute(exec_query).await.unwrap();
        let exec_version_v2 = gents_store::graphql::document_composite_version(
            &exec_resp_v2["data"]["InferenceExecution"][0],
            "in_flight_currency_test",
        )
        .unwrap()
        .unwrap()
        .cid;
        assert_ne!(
            exec_version_v1, exec_version_v2,
            "in-place edit must advance the composite document version"
        );

        let build_agent = |exec_doc: &str, exec_version: &str, max_turns: usize| {
            let mut configured = crate::runtime::agent::PendingAgent::new("general")
                .build_with_identity_for_test(gents_store::test_support::test_identity(
                    "in-flight-currency",
                ));
            let agent = Arc::make_mut(&mut configured.agent);
            agent.agent_did = binding.agent_did.clone();
            agent.max_turns = max_turns;
            agent.max_turns_provenance = MaxTurnsProvenance::ExecutionProfile;
            agent.configuration = ResolvedConfiguration::Documents(SelectedConfiguration::new(
                signed.node.clone(),
                actor.clone(),
                vec![
                    SelectedConfigurationDocument {
                        collection: Collection::Agent,
                        version: agent_version.clone(),
                        doc_id: agent_doc_id.clone(),
                        logical_id: None,
                    },
                    SelectedConfigurationDocument {
                        collection: Collection::InferenceExecution,
                        version: exec_version.to_owned(),
                        doc_id: exec_doc.to_owned(),
                        logical_id: None,
                    },
                ],
            ));
            configured.agent
        };

        let make_snapshot = |generation: u64, agent: Arc<ResolvedAgent>| {
            Arc::new(ActiveRuntimeSnapshot {
                generation,
                node: None,
                local_did: node_did.clone(),
                workspace_root_revision: None,
                default_agent_did: binding.agent_did.clone(),
                agents: rapidhash::RapidHashMap::from_iter([(binding.agent_did.clone(), agent)]),
                tool_configs: Default::default(),
                tool_surfaces: Default::default(),
                backend_admission_configs: Default::default(),
                unavailable_agents: Default::default(),
                active_schedules: Default::default(),
                unavailable_schedules: Default::default(),
                active_event_triggers: Default::default(),
                unavailable_event_triggers: Default::default(),
                active_tasks: Default::default(),
                placement_basis: Default::default(),
                placement_bodies: Default::default(),
                dispatchers: Default::default(),
                agent_executor_capacities: Default::default(),
            })
        };

        // Admitted selection points to a revoked/missing execution doc, so
        // `ensure_selection` consults the active snapshot.
        let admitted = build_agent("revoked-exec-doc", "v0", 10);
        let stale_replacement = build_agent(&exec_doc_id, &exec_version_v1, 15);
        let fresh_replacement = build_agent(&exec_doc_id, &exec_version_v2, 44);

        let (snapshot_tx, snapshot_rx) = watch::channel(make_snapshot(2, stale_replacement));
        let active_snapshots = ActiveSnapshots::default();
        active_snapshots.bind(snapshot_rx);
        let request = test_request(&binding.agent_did, "currency-req");
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut selection = InFlightSelection::new(
            admitted,
            request,
            1,
            Some(active_snapshots),
            None,
            CancellationToken::new(),
            shutdown_rx,
        );
        selection.wait_bound = Duration::ZERO;

        // Generation 2 is visible (`selected_by` granted) but STALE after the
        // in-place edit: `ensure_selection` must refuse to adopt stale settings.
        let stale_result = selection.ensure_selection(true).await;
        assert!(
            matches!(stale_result, Err(ConfigurationVisibilityError::Unavailable)),
            "stale replacement generation must not be adopted: {stale_result:?}"
        );

        // Once generation 3 publishes with the current composite CID, adoption
        // succeeds with the edited `max_turns = 44`.
        snapshot_tx
            .send(make_snapshot(3, fresh_replacement))
            .unwrap();
        let adopted = selection
            .ensure_selection(true)
            .await
            .expect("current replacement generation must succeed")
            .expect("compatible current replacement must return adopted settings");
        assert_eq!(adopted.max_turns, 44);

        signed.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn in_flight_selection_reconciles_detached_and_deleted_datastore_surface() {
        use gents_inference::resolved::{SelectedConfiguration, SelectedConfigurationDocument};
        use gents_store::collection::Collection;

        let signed = gents_documents::test_support::SignedHome::enroll(
            crate::support::trial_store("in-flight-detached-surface").await,
            "in-flight-detached-surface",
        )
        .await;
        let binding = gents_inference::test_support::default_agent(&signed).await;
        let agent_identity = gents_store::identity::resolve_agent_identity(
            signed.store.node_identity.as_ref(),
            &binding,
        )
        .unwrap();
        let actor = identity::Did::new(agent_identity.did()).unwrap();
        let node_did = signed.node_did().to_owned();
        let agent_did = binding.agent_did.clone();
        let tools_id = format!("{agent_did}:tools");
        let context_id = format!("{agent_did}:context");

        let apply_docs = |docs: Vec<(Collection, serde_json::Value)>| {
            gents_documents::DesiredStateApplyPlan::new(
                docs.into_iter()
                    .map(
                        |(collection, value)| gents_documents::DesiredStateApplyDocument {
                            collection,
                            add: value.clone(),
                            update: value,
                        },
                    )
                    .collect(),
            )
            .unwrap()
        };

        // Attach a DatastoreToolSurface to the agent's Tools so DefraDB grants
        // real `selected_by` visibility on it.
        let attach_plan = apply_docs(vec![
            (
                Collection::DatastoreToolSurface,
                serde_json::json!({
                    "node_did": node_did,
                    "surface_id": "scratch-surface",
                    "display_name": "Scratch",
                    "enabled": true,
                    "entries": { "entries": [] },
                }),
            ),
            (
                Collection::Tools,
                serde_json::json!({
                    "node_did": node_did,
                    "tools_id": tools_id,
                    "datastore": {
                        "datastore_tool_surface_ids": ["scratch-surface"],
                    },
                }),
            ),
        ]);
        signed
            .user_access
            .transact_write("in_flight_surface.attach", |txn| {
                let attach_plan = attach_plan.clone();
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        &attach_plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();

        let query_doc = |collection: &str, filter_field: &str, filter_val: &str| {
            format!(
                "{{ {collection}(filter: {{{filter_field}: {{_eq: \"{}\"}}}}) {{ _docID _version {{ cid height fieldName }} }} }}",
                gents_store::graphql::escape_graphql_string(filter_val)
            )
        };
        let extract_doc = |resp: &serde_json::Value, collection: &str| -> (String, String) {
            let row = &resp["data"][collection][0];
            let doc_id = row["_docID"].as_str().unwrap().to_owned();
            let cid = gents_store::graphql::document_composite_version(row, "surface_rebind_test")
                .unwrap()
                .unwrap()
                .cid;
            (doc_id, cid)
        };

        let (agent_doc_id, agent_version) = extract_doc(
            &signed
                .user_access
                .execute(&query_doc("Agent", "agent_did", &agent_did))
                .await
                .unwrap(),
            "Agent",
        );
        let (context_doc_id, context_version) = extract_doc(
            &signed
                .user_access
                .execute(&query_doc("AgentContext", "context_id", &context_id))
                .await
                .unwrap(),
            "AgentContext",
        );
        let (tools_doc_id, tools_version_v1) = extract_doc(
            &signed
                .user_access
                .execute(&query_doc("Tools", "tools_id", &tools_id))
                .await
                .unwrap(),
            "Tools",
        );
        let (surface_doc_id, surface_version) = extract_doc(
            &signed
                .user_access
                .execute(&query_doc(
                    "DatastoreToolSurface",
                    "surface_id",
                    "scratch-surface",
                ))
                .await
                .unwrap(),
            "DatastoreToolSurface",
        );

        let runtime_node = Arc::new(gents_store::identity::RuntimeNode {
            node_did: node_did.clone(),
            identity: signed.store.node_identity.clone(),
            default_agent_did: agent_did.clone(),
            display_name: Some("in-flight-detached-surface".to_owned()),
            enabled: true,
        });
        let build_agent = |docs: Vec<SelectedConfigurationDocument>| {
            let mut configured = crate::runtime::agent::PendingAgent::new("general")
                .build_with_identity_for_test(gents_store::test_support::test_identity(
                    "in-flight-detached-surface",
                ));
            let agent = Arc::make_mut(&mut configured.agent);
            agent.node = Arc::clone(&runtime_node);
            agent.agent_did = agent_did.clone();
            agent.agent_identity = agent_identity.clone();
            agent.configuration = ResolvedConfiguration::Documents(SelectedConfiguration::new(
                signed.node.clone(),
                actor.clone(),
                docs,
            ));
            configured.agent
        };

        let make_snapshot = |generation: u64, agent: Arc<ResolvedAgent>| {
            let tool_config = Arc::new(gents_tools::surface::AgentToolSurfaceConfig::default());
            let tool_surface = Arc::new(
                tool_config.resolve_with_agent_tools_for_runtime_availability(
                    gents_tools::surface::RuntimeToolAvailability::all(),
                    gents_documents::AgentToolConfig::default(),
                ),
            );
            Arc::new(ActiveRuntimeSnapshot {
                generation,
                node: None,
                local_did: node_did.clone(),
                workspace_root_revision: None,
                default_agent_did: agent_did.clone(),
                agents: rapidhash::RapidHashMap::from_iter([(agent_did.clone(), agent)]),
                tool_configs: rapidhash::RapidHashMap::from_iter([(
                    agent_did.clone(),
                    tool_config,
                )]),
                tool_surfaces: rapidhash::RapidHashMap::from_iter([(
                    agent_did.clone(),
                    tool_surface,
                )]),
                backend_admission_configs: Default::default(),
                unavailable_agents: Default::default(),
                active_schedules: Default::default(),
                unavailable_schedules: Default::default(),
                active_event_triggers: Default::default(),
                unavailable_event_triggers: Default::default(),
                active_tasks: Default::default(),
                placement_basis: Default::default(),
                placement_bodies: Default::default(),
                dispatchers: Default::default(),
                agent_executor_capacities: Default::default(),
            })
        };

        let admitted = build_agent(vec![
            SelectedConfigurationDocument {
                collection: Collection::Agent,
                version: agent_version.clone(),
                doc_id: agent_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::AgentContext,
                version: context_version.clone(),
                doc_id: context_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::Tools,
                version: tools_version_v1.clone(),
                doc_id: tools_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::DatastoreToolSurface,
                version: surface_version.clone(),
                doc_id: surface_doc_id.clone(),
                logical_id: Some("scratch-surface".to_owned()),
            },
        ]);

        let (snapshot_tx, snapshot_rx) = watch::channel(make_snapshot(1, Arc::clone(&admitted)));
        let active_snapshots = ActiveSnapshots::default();
        active_snapshots.bind(snapshot_rx);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);

        let rebinding_source = super::super::tool_rebinding::RebindingSource {
            tool_runtime: gents_tools::surface::ToolRuntimeContext::oneshot_with_node_did(
                signed.node.clone(),
                &node_did,
            ),
            active_snapshots: active_snapshots.clone(),
            agent_targets: Vec::new(),
        };
        let wire_selection = |request_id: &str| {
            let mut selection = InFlightSelection::new(
                Arc::clone(&admitted),
                test_request(&agent_did, request_id),
                1,
                Some(active_snapshots.clone()),
                None,
                CancellationToken::new(),
                shutdown_rx.clone(),
            );
            selection.wait_bound = Duration::ZERO;
            let selection = Arc::new(selection);
            let rebinding = Arc::new(super::super::tool_rebinding::RequestToolRebinding::new(
                rebinding_source.clone(),
                &admitted,
                1,
                &[],
                gents_loop::tool::ToolRequestContext {
                    request_id: request_id.to_owned(),
                    request_doc_id: format!("doc-{request_id}"),
                    node_did: node_did.clone(),
                    agent_did: agent_did.clone(),
                    session_id: format!("session-{request_id}"),
                    caused_by_source_doc_id: None,
                    admitted_client: None,
                    withhold_ask: false,
                },
                Arc::clone(&selection),
            ));
            selection.set_detached_surface_reconciler(rebinding.detached_surface_reconciler());
            (selection, rebinding)
        };

        let (selection, rebinding) = wire_selection("detached-surface-req");
        let (concurrent_selection, concurrent_rebinding) = wire_selection("concurrent-req");

        // Before detach/delete, admitted selection is visible and stays on gen 1.
        assert!(selection.ensure_selection(true).await.unwrap().is_none());

        // Agent detaches `scratch-surface` from its own `Tools` and deletes the
        // now-unreferenced `DatastoreToolSurface` after its own `Tools` commit
        // timed out as `Unpublished` (`pending_own_rebind = true`).
        let detach_plan = apply_docs(vec![(
            Collection::Tools,
            serde_json::json!({
                "node_did": node_did,
                "tools_id": tools_id,
                "datastore": {
                    "datastore_tool_surface_ids": [],
                },
            }),
        )]);
        signed
            .user_access
            .transact_write("in_flight_surface.detach", |txn| {
                let detach_plan = detach_plan.clone();
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        &detach_plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        rebinding.mark_pending_own_rebind_for_test();
        signed
            .user_access
            .transact_write("in_flight_surface.delete", |txn| {
                let surface_doc_id = surface_doc_id.clone();
                Box::pin(async move {
                    txn.delete_document_with_schema(
                        gents_protocol::schemas::DATASTORE_TOOL_SURFACE_NAME,
                        &surface_doc_id,
                        gents_protocol::schemas::DATASTORE_TOOL_SURFACE,
                    )
                    .await?;
                    Ok::<(), gents_store::config_client::ConfigClientError>(())
                })
            })
            .await
            .unwrap();

        // 1. Stale active snapshot (gen 1) must pause rather than proceed unverified.
        assert!(
            matches!(
                selection.ensure_selection(true).await,
                Err(ConfigurationVisibilityError::Unavailable)
            ),
            "must not proceed before a newer generation drops the deleted surface"
        );
        assert!(!rebinding.has_staged_for_test());

        // 2. Newer generation still referencing the deleted surface must pause.
        let still_referenced_agent = build_agent(vec![
            SelectedConfigurationDocument {
                collection: Collection::Agent,
                version: agent_version.clone(),
                doc_id: agent_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::AgentContext,
                version: context_version.clone(),
                doc_id: context_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::Tools,
                version: tools_version_v1.clone(),
                doc_id: tools_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::DatastoreToolSurface,
                version: surface_version,
                doc_id: surface_doc_id,
                logical_id: Some("scratch-surface".to_owned()),
            },
        ]);
        snapshot_tx
            .send(make_snapshot(2, still_referenced_agent))
            .unwrap();
        assert!(
            matches!(
                selection.ensure_selection(true).await,
                Err(ConfigurationVisibilityError::Unavailable)
            ),
            "generation still referencing a deleted/revoked surface must pause"
        );
        assert!(!rebinding.has_staged_for_test());

        // 3. Stale non-current generation (Tools v1 CID instead of v2) must pause.
        let stale_tools_agent = build_agent(vec![
            SelectedConfigurationDocument {
                collection: Collection::Agent,
                version: agent_version.clone(),
                doc_id: agent_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::AgentContext,
                version: context_version.clone(),
                doc_id: context_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::Tools,
                version: tools_version_v1,
                doc_id: tools_doc_id.clone(),
                logical_id: None,
            },
        ]);
        snapshot_tx
            .send(make_snapshot(3, stale_tools_agent))
            .unwrap();
        assert!(
            matches!(
                selection.ensure_selection(true).await,
                Err(ConfigurationVisibilityError::Unavailable)
            ),
            "stale non-current generation must not reconcile"
        );
        assert!(!rebinding.has_staged_for_test());

        // Publish current gen 4 with Tools v2 and without the deleted surface.
        let (_, tools_version_v2) = extract_doc(
            &signed
                .user_access
                .execute(&query_doc("Tools", "tools_id", &tools_id))
                .await
                .unwrap(),
            "Tools",
        );
        let rebound_agent = build_agent(vec![
            SelectedConfigurationDocument {
                collection: Collection::Agent,
                version: agent_version.clone(),
                doc_id: agent_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::AgentContext,
                version: context_version,
                doc_id: context_doc_id.clone(),
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::Tools,
                version: tools_version_v2.clone(),
                doc_id: tools_doc_id.clone(),
                logical_id: None,
            },
        ]);
        snapshot_tx.send(make_snapshot(4, rebound_agent)).unwrap();

        // 4. Mid-turn configuration_guard (`at_turn_boundary == false`) must still pause.
        assert!(
            matches!(
                selection.ensure_selection(false).await,
                Err(ConfigurationVisibilityError::Unavailable)
            ),
            "mid-turn configuration_guard must not reconcile detached surfaces"
        );
        assert!(!rebinding.has_staged_for_test());

        // 5. Concurrent/external request (`pending_own_rebind == false`) must still pause
        //    so it never continues with its un-rebound stale toolset.
        assert!(
            matches!(
                concurrent_selection.ensure_selection(true).await,
                Err(ConfigurationVisibilityError::Unavailable)
            ),
            "concurrent request without pending own rebind must still pause"
        );
        assert!(!concurrent_rebinding.has_staged_for_test());

        // 6. Self-detaching request at turn boundary reconciles atomically AND
        //    stages the rebuilt toolset without the deleted surface.
        assert!(selection
            .ensure_selection(true)
            .await
            .expect("gen 4 without detached surface must continue instead of pausing")
            .is_none());
        {
            let bound = selection.state.lock().await;
            assert_eq!(bound.generation, 4);
            assert!(
                !has_datastore_tool_surfaces(&bound.configuration),
                "reconciled configuration must drop the deleted DatastoreToolSurface"
            );
        }
        assert!(
            rebinding.staged_tool_names_for_test().is_some(),
            "reconciled turn boundary must atomically stage the rebuilt toolset"
        );

        // 7. Switching a core retained document (AgentContext) must STILL pause
        //    immediately even when pending_own_rebind is true and a newer generation published.
        let switch_ctx_plan = apply_docs(vec![
            (
                Collection::AgentContext,
                serde_json::json!({
                    "node_did": node_did,
                    "context_id": "replacement-context",
                    "system_prompt": "New context",
                    "tools_id": tools_id,
                }),
            ),
            (
                Collection::Agent,
                serde_json::json!({
                    "node_did": node_did,
                    "agent_did": agent_did,
                    "creation_nonce": binding.creation_nonce,
                    "display_name": "general",
                    "context_id": "replacement-context",
                    "inference_profile_id": format!("{agent_did}:inference"),
                    "enabled": true,
                }),
            ),
        ]);
        signed
            .user_access
            .transact_write("in_flight_surface.switch_context", |txn| {
                let switch_ctx_plan = switch_ctx_plan.clone();
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        &switch_ctx_plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        let (_, new_agent_version) = extract_doc(
            &signed
                .user_access
                .execute(&query_doc("Agent", "agent_did", &agent_did))
                .await
                .unwrap(),
            "Agent",
        );
        let (new_ctx_doc_id, new_ctx_version) = extract_doc(
            &signed
                .user_access
                .execute(&query_doc(
                    "AgentContext",
                    "context_id",
                    "replacement-context",
                ))
                .await
                .unwrap(),
            "AgentContext",
        );
        let switched_ctx_agent = build_agent(vec![
            SelectedConfigurationDocument {
                collection: Collection::Agent,
                version: new_agent_version,
                doc_id: agent_doc_id,
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::AgentContext,
                version: new_ctx_version,
                doc_id: new_ctx_doc_id,
                logical_id: None,
            },
            SelectedConfigurationDocument {
                collection: Collection::Tools,
                version: tools_version_v2,
                doc_id: tools_doc_id,
                logical_id: None,
            },
        ]);
        snapshot_tx
            .send(make_snapshot(5, switched_ctx_agent))
            .unwrap();

        let (selection_with_revoked_ctx, rebinding_with_revoked_ctx) =
            wire_selection("revoked-ctx-req");
        rebinding_with_revoked_ctx.mark_pending_own_rebind_for_test();
        assert!(
            matches!(
                selection_with_revoked_ctx.ensure_selection(true).await,
                Err(ConfigurationVisibilityError::Unavailable)
            ),
            "revoked AgentContext must still pause immediately even if a datastore surface was also detached"
        );
        assert!(!rebinding_with_revoked_ctx.has_staged_for_test());

        signed.node.shutdown().await.unwrap();
    }
}
