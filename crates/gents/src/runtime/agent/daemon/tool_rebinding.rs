use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_inference::resolved::visibility::ConfigurationVisibilityError;
use gents_inference::resolved::ResolvedConfiguration;
use gents_loop::loop_stream::{ReboundTools, ToolRebinding};
use gents_loop::tool::{BoxFuture, ToolDyn, ToolRequestContext};
use gents_toolcalls::call::hook::{DefraSessionHook, HookToolBindings};
use gents_tools::surface::ToolRuntimeContext;
use gents_tools::tools_rebinding::{OwnToolsRebinding, ToolsRebinding};

use super::in_flight_selection::{
    DetachedSurfaceReconciler, Publication as SelectionPublication, ReconcileDetachedSurfaceRequest,
};
use crate::runtime::agent::runtime::slot_tools::{ActiveSnapshots, SlotTools};

mod receipt;

/// How long a config call that committed its own Tools waits for a
/// generation holding the change: the watcher starts reconciling within its
/// debounce ceiling, and a second ceiling covers resolving and activating
/// it. A change still unpublished then applies from the next request.
const REBINDING_WAIT: Duration =
    crate::runtime::agent::runtime::control_watcher::CONTROL_RECONCILE_DEBOUNCE.saturating_mul(2);

/// Lean `RuntimeReconcile.ToolRebinding.Publication`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Publication {
    Older,
    Unavailable,
    Runs,
}

/// Lean `RuntimeReconcile.ToolRebinding.Answer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Rebind,
    Wait,
    Keep,
}

/// Lean `RuntimeReconcile.ToolRebinding.answer`.
fn answer(
    publication: Publication,
    visible: bool,
    versions_current: bool,
    expired: bool,
) -> Answer {
    match publication {
        Publication::Unavailable => Answer::Keep,
        Publication::Runs if visible && versions_current => Answer::Rebind,
        Publication::Runs | Publication::Older if expired => Answer::Keep,
        Publication::Runs | Publication::Older => Answer::Wait,
    }
}

/// What a slot shares with the requests it runs so they can rebind.
#[derive(Clone)]
pub(in crate::runtime::agent) struct RebindingSource {
    pub(in crate::runtime::agent) tool_runtime: ToolRuntimeContext,
    pub(in crate::runtime::agent) active_snapshots: ActiveSnapshots,
    /// The agent targets the slot's `agent_new` offers.
    pub(in crate::runtime::agent) agent_targets: Vec<String>,
}

/// The generation a request's current toolset was built from.
struct Bound {
    generation: u64,
    configuration: ResolvedConfiguration,
    held: receipt::Held,
}

struct Staged {
    rebound: ReboundTools,
    bindings: HookToolBindings,
}

/// One running request's toolset: its config call stages a rebuilt one after
/// committing the request's own Tools, and the loop takes it at the next turn
/// boundary.
pub(super) struct RequestToolRebinding {
    source: RebindingSource,
    agent_did: String,
    request: ToolRequestContext,
    bound: nuclei::sync::Mutex<Bound>,
    staged: std::sync::Mutex<Option<Staged>>,
    pending_own_rebind: AtomicBool,
    in_flight_selection: Arc<super::in_flight_selection::InFlightSelection>,
}

impl RequestToolRebinding {
    pub(super) fn new(
        source: RebindingSource,
        agent: &gents_inference::resolved::ResolvedAgent,
        generation: u64,
        tools: &[Box<dyn ToolDyn>],
        request: ToolRequestContext,
        in_flight_selection: Arc<super::in_flight_selection::InFlightSelection>,
    ) -> Self {
        let held = receipt::Held {
            tools: advertised(tools)
                .into_iter()
                .filter(|name| {
                    !request.withhold_ask || name != gents_protocol::tool_names::ASK_TOOL_NAME
                })
                .collect(),
            targets: source.agent_targets.clone(),
        };
        Self {
            source,
            agent_did: agent.agent_did.clone(),
            request,
            bound: nuclei::sync::Mutex::new(Bound {
                generation,
                configuration: agent.configuration.clone(),
                held,
            }),
            staged: std::sync::Mutex::new(None),
            pending_own_rebind: AtomicBool::new(false),
            in_flight_selection,
        }
    }

    /// The loop's side: the staged toolset, whose hook bindings replace the
    /// request's as the loop takes it.
    pub(super) fn loop_rebinding(self: &Arc<Self>, hook: DefraSessionHook) -> ToolRebinding {
        let rebinding = self.clone();
        Arc::new(move || {
            let staged = rebinding
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let hook = hook.clone();
            Box::pin(async move {
                let staged = staged?;
                hook.rebind_tools(staged.bindings);
                Some(staged.rebound)
            })
        })
    }

    /// Returns a weak-referenced turn-boundary callback for `InFlightSelection`
    /// that reconciles a self-detached and deleted `DatastoreToolSurface` only
    /// when this request's own config call left a pending unpublished rebind,
    /// atomically rebuilding/staging the new toolset and updating selection.
    pub(super) fn detached_surface_reconciler(self: &Arc<Self>) -> DetachedSurfaceReconciler {
        let weak = Arc::downgrade(self);
        Arc::new(move |request| {
            let weak = weak.clone();
            Box::pin(async move {
                let Some(rebinding) = weak.upgrade() else {
                    return Ok(false);
                };
                rebinding.reconcile_detached_surface(request).await
            })
        })
    }

    #[cfg(test)]
    pub(super) fn mark_pending_own_rebind_for_test(&self) {
        self.pending_own_rebind.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn has_staged_for_test(&self) -> bool {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    #[cfg(test)]
    pub(super) fn staged_tool_names_for_test(&self) -> Option<Vec<String>> {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|staged| advertised(&staged.rebound.tools))
    }

    async fn reconcile_detached_surface(
        &self,
        mut request: ReconcileDetachedSurfaceRequest,
    ) -> Result<bool, ConfigurationVisibilityError> {
        if !self.pending_own_rebind.load(Ordering::Acquire) {
            return Ok(false);
        }
        let mut bound = self.bound.lock().await;
        if bound.generation > request.bound_generation {
            return Ok(true);
        }
        let Some(mut snapshots) = self.source.active_snapshots.receiver() else {
            return Ok(false);
        };

        loop {
            let snapshot = snapshots.borrow_and_update().clone();
            if let Some(outcome) = self
                .try_reconcile_snapshot(&snapshot, &request, &mut bound)
                .await?
            {
                return Ok(outcome);
            }

            let expired = nuclei::time::Instant::now() >= request.deadline
                || request.request_token.is_cancelled()
                || *request.shutdown.borrow();
            if expired {
                return Ok(false);
            }
            nuclei::select! {
                biased;
                _ = request.request_token.cancelled() => return Ok(false),
                _ = request.shutdown.changed() => return Ok(false),
                changed = snapshots.changed() => {
                    if changed.is_err() {
                        return Ok(false);
                    }
                }
                () = nuclei::time::sleep_until(request.deadline) => {}
            }
        }
    }

    async fn try_reconcile_snapshot(
        &self,
        snapshot: &ActiveRuntimeSnapshot,
        request: &ReconcileDetachedSurfaceRequest,
        bound: &mut Bound,
    ) -> Result<Option<bool>, ConfigurationVisibilityError> {
        let (publication, replacement) = super::in_flight_selection::observe(
            snapshot,
            request.bound_generation,
            &self.agent_did,
        );
        match publication {
            SelectionPublication::Unavailable => {
                self.pending_own_rebind.store(false, Ordering::Release);
                return Ok(Some(false));
            }
            SelectionPublication::Older | SelectionPublication::AwaitingProbe => {
                return Ok(None);
            }
            SelectionPublication::Runs => {}
        }

        let agent = replacement.expect("runs publication carries resolved agent");
        let (visible, current) =
            super::in_flight_selection::check_replacement_current(&agent.configuration).await?;
        if !visible || !current {
            return Ok(None);
        }
        if !super::in_flight_selection::same_retained_non_surface_roots(
            &request.bound_configuration,
            &agent.configuration,
        ) {
            return Ok(Some(false));
        }
        let candidate = super::in_flight_selection::replace_rebound_tools(
            &request.bound_configuration,
            &agent.configuration,
        );
        if !super::in_flight_selection::check_retained(&candidate).await? {
            return Ok(Some(false));
        }
        let (Some(tool_config), Some(surface)) = (
            snapshot.tool_configs.get(&self.agent_did),
            snapshot.tool_surfaces.get(&self.agent_did),
        ) else {
            return Ok(Some(false));
        };
        let tools = match SlotTools::build(&self.source.tool_runtime, agent, surface).await {
            Ok(tools) => tools,
            Err(error) => {
                use crate::runtime::agent::runtime::tool_surface_failure::{
                    classify_surface_failure, SurfaceFailureAction,
                };
                tracing::warn!(
                    agent_did = %self.agent_did,
                    generation = snapshot.generation,
                    error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                    "failed to rebuild toolset while reconciling detached datastore surface; pausing in resumable state"
                );
                if classify_surface_failure(error.as_ref()) != SurfaceFailureAction::RetryWaiting {
                    self.pending_own_rebind.store(false, Ordering::Release);
                }
                return Ok(Some(false));
            }
        };
        let Ok(prepared_settings) = self
            .in_flight_selection
            .prepare_reconciled_settings(&request.bound_configuration, agent)
        else {
            self.pending_own_rebind.store(false, Ordering::Release);
            return Ok(Some(false));
        };

        let to_generation = self
            .in_flight_selection
            .commit_reconciled_tools(snapshot.generation, agent, prepared_settings)
            .await;
        let bound_tools =
            gents_loop::tool::bind_request_tools(tools.loop_tools, self.request.clone());
        let adopted = receipt::Held::offered_by(advertised(&bound_tools), surface);
        *self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Staged {
            rebound: ReboundTools {
                tools: bound_tools,
                preamble: Some(
                    tools
                        .prompt_builder
                        .preamble_for_request(self.request.withhold_ask)
                        .to_owned(),
                ),
                configuration_guard: None,
            },
            bindings: HookToolBindings {
                background_tool_registry: tools.background_tool_registry,
                remote_tools: tools.remote_tools,
                job_tools: tools.job_tools,
                ..Default::default()
            }
            .with_goal_tool_authority(
                tool_config.goal_tools_requested(),
                tool_config.goal_creation_requested(),
            ),
        });
        *bound = Bound {
            generation: snapshot.generation,
            configuration: agent.configuration.clone(),
            held: adopted,
        };
        self.pending_own_rebind.store(false, Ordering::Release);
        tracing::info!(
            agent_did = %self.agent_did,
            from_generation = request.bound_generation,
            to_generation,
            "in-flight request reconciled detached datastore tool surface and staged rebuilt toolset"
        );
        Ok(Some(true))
    }

    async fn rebind(&self) -> ToolsRebinding {
        let mut bound = self.bound.lock().await;
        if !tools_moved(&bound.configuration).await {
            return ToolsRebinding::NotOwn;
        }
        let Some(mut snapshots) = self.source.active_snapshots.receiver() else {
            self.pending_own_rebind.store(true, Ordering::Release);
            return ToolsRebinding::Unpublished;
        };
        let deadline = nuclei::time::Instant::now() + REBINDING_WAIT;
        loop {
            let snapshot = snapshots.borrow_and_update().clone();
            let observed = observe(&snapshot, bound.generation, &self.agent_did).await;
            let expired = nuclei::time::Instant::now() >= deadline;
            match answer(
                observed.publication,
                observed.visible,
                observed.versions_current,
                expired,
            ) {
                Answer::Rebind => return self.stage(&snapshot, &mut bound).await,
                Answer::Keep => {
                    return match observed.unavailable {
                        Some(reason) => {
                            self.pending_own_rebind.store(false, Ordering::Release);
                            ToolsRebinding::Unrunnable { reason }
                        }
                        None => {
                            self.pending_own_rebind.store(true, Ordering::Release);
                            ToolsRebinding::Unpublished
                        }
                    };
                }
                Answer::Wait => {
                    nuclei::select! {
                        changed = snapshots.changed() => if changed.is_err() {
                            self.pending_own_rebind.store(true, Ordering::Release);
                            return ToolsRebinding::Unpublished;
                        },
                        () = nuclei::time::sleep_until(deadline) => {}
                    }
                }
            }
        }
    }

    /// Builds `snapshot`'s toolset for the agent as its slot does and stages
    /// it with the hook bindings and the configuration check it came with.
    async fn stage(&self, snapshot: &ActiveRuntimeSnapshot, bound: &mut Bound) -> ToolsRebinding {
        let (Some(agent), Some(tool_config), Some(surface)) = (
            snapshot.agents.get(&self.agent_did),
            snapshot.tool_configs.get(&self.agent_did),
            snapshot.tool_surfaces.get(&self.agent_did),
        ) else {
            self.pending_own_rebind.store(true, Ordering::Release);
            return ToolsRebinding::Unpublished;
        };
        let tools = match SlotTools::build(&self.source.tool_runtime, agent, surface).await {
            Ok(tools) => tools,
            Err(error) => {
                use crate::runtime::agent::runtime::tool_surface_failure::{
                    classify_surface_failure, SurfaceFailureAction,
                };
                if classify_surface_failure(error.as_ref()) == SurfaceFailureAction::RetryWaiting {
                    tracing::warn!(
                        agent_did = %self.agent_did,
                        error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                        "transient store failure while rebinding tools; keeping current tools until next request"
                    );
                    self.pending_own_rebind.store(true, Ordering::Release);
                    return ToolsRebinding::Unpublished;
                }
                self.pending_own_rebind.store(false, Ordering::Release);
                return ToolsRebinding::Unrunnable {
                    reason: gents_protocol::failure_text::BoundedErrorChain(error.as_ref())
                        .to_string(),
                };
            }
        };
        let bound_tools =
            gents_loop::tool::bind_request_tools(tools.loop_tools, self.request.clone());
        let adopted = receipt::Held::offered_by(advertised(&bound_tools), surface);
        let rebound = receipt::rebound(&bound.held, &adopted, surface, snapshot);
        self.in_flight_selection
            .sync_rebound_tools(snapshot.generation, agent)
            .await;
        *self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Staged {
            rebound: ReboundTools {
                tools: bound_tools,
                preamble: Some(
                    tools
                        .prompt_builder
                        .preamble_for_request(self.request.withhold_ask)
                        .to_owned(),
                ),
                configuration_guard: None,
            },
            bindings: HookToolBindings {
                background_tool_registry: tools.background_tool_registry,
                remote_tools: tools.remote_tools,
                job_tools: tools.job_tools,
                ..Default::default()
            }
            .with_goal_tool_authority(
                tool_config.goal_tools_requested(),
                tool_config.goal_creation_requested(),
            ),
        });
        *bound = Bound {
            generation: snapshot.generation,
            configuration: agent.configuration.clone(),
            held: adopted,
        };
        self.pending_own_rebind.store(false, Ordering::Release);
        rebound
    }
}

impl OwnToolsRebinding for RequestToolRebinding {
    fn after_tools_commit(&self) -> BoxFuture<'_, ToolsRebinding> {
        Box::pin(self.rebind())
    }
}

/// Whether the Tools or DatastoreToolSurface documents a generation resolved
/// have moved since.
async fn tools_moved(configuration: &ResolvedConfiguration) -> bool {
    match configuration {
        ResolvedConfiguration::Static => false,
        ResolvedConfiguration::Documents(selection) => {
            !matches!(
                selection
                    .current_in(gents_store::collection::Collection::Tools)
                    .await,
                Ok(true)
            ) || !matches!(
                selection
                    .current_in(gents_store::collection::Collection::DatastoreToolSurface)
                    .await,
                Ok(true)
            )
        }
    }
}

struct Observed {
    publication: Publication,
    visible: bool,
    versions_current: bool,
    unavailable: Option<String>,
}

/// What the active generation holds for the agent, read as the agent, as a
/// fresh request's configuration admission reads it.
async fn observe(snapshot: &ActiveRuntimeSnapshot, built: u64, agent_did: &str) -> Observed {
    let observed = |publication, visible, versions_current, unavailable| Observed {
        publication,
        visible,
        versions_current,
        unavailable,
    };
    if snapshot.generation <= built {
        return observed(Publication::Older, false, false, None);
    }
    let Some(agent) = snapshot.agents.get(agent_did) else {
        let reason = snapshot.unavailable_agents.get(agent_did).map_or_else(
            || "the runtime does not run the agent".to_owned(),
            |unavailable| unavailable.rejection_text().to_owned(),
        );
        return observed(Publication::Unavailable, false, false, Some(reason));
    };
    match &agent.configuration {
        ResolvedConfiguration::Static => observed(Publication::Runs, true, true, None),
        ResolvedConfiguration::Documents(selection) => match selection.check_current().await {
            Ok(current) => observed(Publication::Runs, true, current, None),
            Err(_) => observed(Publication::Runs, false, false, None),
        },
    }
}

fn advertised(tools: &[Box<dyn ToolDyn>]) -> Vec<String> {
    tools
        .iter()
        .filter(|tool| !tool.hidden())
        .map(|tool| tool.name())
        .collect()
}

#[cfg(test)]
#[test]
fn the_rebinding_answer_replays_the_lean_owner() {
    gents_lean_vocab::families::runtime_reconcile_tool_rebinding_answer::replay::<
        Answer,
        Publication,
    >(|i| answer(i.publication, i.visible, i.versions_current, i.expired));
    gents_lean_vocab::families::runtime_reconcile_tool_rebinding_change::replay::<receipt::Change>(
        |i| receipt::change(i.held, i.selected, i.offered),
    );
}
